//! Service Supervisor DAG Planner & Lifecycle Controller (`task/launchd.rs`).
//!
//! Models macOS `launchd` / Linux `systemd` service orchestration in pure `#![no_std]` Rust:
//! - `ServiceUnitSpec` dependency declarations (`after`, `requires`), optional socket activation
//!   port, restart policy, watchdog timeout, restart budget, and cgroup binding.
//! - Kahn topological DAG boot planner (`compute_boot_order`) that rejects missing hard
//!   dependencies and circular dependency graphs without recursion.
//! - Explicit lifecycle state machine (`Inactive -> Starting -> Active -> Reloading ->
//!   Degraded -> Failed -> Stopped`) with guarded transitions, idempotent on-demand socket
//!   activation (`trigger_socket_activation`), exponential backoff restart scheduling
//!   (`base_ms << attempts.min(6)`), and watchdog timeout sweeps (`check_watchdogs`).

#![allow(dead_code)]

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Default base delay (ms) used for exponential restart backoff (`base_ms << attempts.min(6)`).
pub const DEFAULT_BACKOFF_BASE_MS: u64 = 100;

/// Maximum exponential shift applied to restart backoff delay (`1 << 6 = 64x` base delay).
pub const MAX_BACKOFF_SHIFT: u32 = 6;

/// Restart behavior when a service exits or trips its watchdog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartPolicy {
    Never,
    OnFailure,
    Always,
}

/// Lifecycle state of a supervised service unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceState {
    Inactive,
    Starting,
    Active,
    Reloading,
    Degraded,
    Failed,
    Stopped,
}

/// Declarative unit specification registered with [`ServiceSupervisor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceUnitSpec {
    pub name: String,
    pub after: Vec<String>,
    pub requires: Vec<String>,
    pub socket_port: Option<u16>,
    pub restart_policy: RestartPolicy,
    pub watchdog_timeout_ms: u64,
    pub max_restarts: u32,
    pub cgroup_name: String,
}

/// Read-only snapshot of a supervised unit's runtime state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceStatus {
    pub name: String,
    pub state: ServiceState,
    pub cgroup_name: String,
    pub socket_port: Option<u16>,
    pub active_pid: Option<u32>,
    pub restart_attempts: u32,
    pub max_restarts: u32,
    pub next_restart_ms: Option<u64>,
    pub started_at_ms: u64,
    pub last_heartbeat_ms: u64,
    pub activations: u64,
    pub reloads: u64,
    pub watchdog_trips: u64,
    pub last_exit_code: Option<i32>,
}

struct ServiceUnit {
    spec: ServiceUnitSpec,
    state: ServiceState,
    active_pid: Option<u32>,
    restart_attempts: u32,
    next_restart_ms: Option<u64>,
    started_at_ms: u64,
    last_heartbeat_ms: u64,
    activations: u64,
    reloads: u64,
    watchdog_trips: u64,
    last_exit_code: Option<i32>,
}

/// Deterministic single-threaded service supervisor coordinating boot order and lifecycle.
pub struct ServiceSupervisor {
    units: BTreeMap<String, ServiceUnit>,
    socket_index: BTreeMap<u16, String>,
    backoff_base_ms: u64,
}

impl Default for ServiceSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

/// Returns `true` when transitioning from `from` to `to` obeys the lifecycle state machine.
pub const fn can_transition(from: ServiceState, to: ServiceState) -> bool {
    match (from, to) {
        (ServiceState::Inactive, ServiceState::Starting | ServiceState::Stopped) => true,
        (
            ServiceState::Starting,
            ServiceState::Active
            | ServiceState::Degraded
            | ServiceState::Failed
            | ServiceState::Stopped,
        ) => true,
        (
            ServiceState::Active,
            ServiceState::Reloading
            | ServiceState::Degraded
            | ServiceState::Failed
            | ServiceState::Stopped
            | ServiceState::Inactive,
        ) => true,
        (
            ServiceState::Reloading,
            ServiceState::Active
            | ServiceState::Degraded
            | ServiceState::Failed
            | ServiceState::Stopped,
        ) => true,
        (
            ServiceState::Degraded,
            ServiceState::Active
            | ServiceState::Reloading
            | ServiceState::Starting
            | ServiceState::Failed
            | ServiceState::Stopped,
        ) => true,
        (
            ServiceState::Failed,
            ServiceState::Starting | ServiceState::Stopped | ServiceState::Inactive,
        ) => true,
        (ServiceState::Stopped, ServiceState::Starting | ServiceState::Inactive) => true,
        _ => false,
    }
}

/// Computes the exponential backoff delay `base_ms << attempts.min(6)` with saturation.
#[inline]
pub const fn backoff_delay_ms(base_ms: u64, attempts: u32) -> u64 {
    let shift = if attempts < MAX_BACKOFF_SHIFT {
        attempts
    } else {
        MAX_BACKOFF_SHIFT
    };
    base_ms.saturating_mul(1u64 << shift)
}

impl ServiceSupervisor {
    /// Creates an empty supervisor with [`DEFAULT_BACKOFF_BASE_MS`].
    pub fn new() -> Self {
        Self {
            units: BTreeMap::new(),
            socket_index: BTreeMap::new(),
            backoff_base_ms: DEFAULT_BACKOFF_BASE_MS,
        }
    }

    /// Creates an empty supervisor with a custom exponential backoff base delay (ms).
    pub fn with_backoff_base_ms(backoff_base_ms: u64) -> Self {
        Self {
            units: BTreeMap::new(),
            socket_index: BTreeMap::new(),
            backoff_base_ms,
        }
    }

    /// Registers a service unit after validating name uniqueness, self-dependencies, and port ownership.
    pub fn register_unit(&mut self, spec: ServiceUnitSpec) -> Result<(), &'static str> {
        if spec.name.is_empty() {
            return Err("service name must not be empty");
        }
        if spec.cgroup_name.is_empty() {
            return Err("cgroup name must not be empty");
        }
        if self.units.contains_key(&spec.name) {
            return Err("duplicate service unit name");
        }
        if spec.after.iter().any(|d| d == &spec.name)
            || spec.requires.iter().any(|d| d == &spec.name)
        {
            return Err("service cannot depend on itself");
        }
        if let Some(port) = spec.socket_port {
            if self.socket_index.contains_key(&port) {
                return Err("socket port already bound by another service");
            }
            self.socket_index.insert(port, spec.name.clone());
        }

        let name = spec.name.clone();
        self.units.insert(
            name,
            ServiceUnit {
                spec,
                state: ServiceState::Inactive,
                active_pid: None,
                restart_attempts: 0,
                next_restart_ms: None,
                started_at_ms: 0,
                last_heartbeat_ms: 0,
                activations: 0,
                reloads: 0,
                watchdog_trips: 0,
                last_exit_code: None,
            },
        );
        Ok(())
    }

    /// Returns a topological boot order across all registered units using Kahn's algorithm.
    ///
    /// Hard `requires` entries must exist as registered units. Weak `after` entries impose
    /// ordering only when the referenced unit is registered. Any cycle returns an error.
    pub fn compute_boot_order(&self) -> Result<Vec<String>, &'static str> {
        let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
        let mut dependents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for name in self.units.keys() {
            in_degree.insert(name.clone(), 0);
            dependents.insert(name.clone(), BTreeSet::new());
        }

        for (name, unit) in &self.units {
            let mut deps: BTreeSet<&str> = BTreeSet::new();
            for req in &unit.spec.requires {
                if !self.units.contains_key(req) {
                    return Err("missing required dependency");
                }
                deps.insert(req.as_str());
            }
            for aft in &unit.spec.after {
                if self.units.contains_key(aft) {
                    deps.insert(aft.as_str());
                }
            }
            for dep in deps {
                if let Some(children) = dependents.get_mut(dep) {
                    if children.insert(name.clone()) {
                        if let Some(deg) = in_degree.get_mut(name) {
                            *deg += 1;
                        }
                    }
                }
            }
        }

        let mut ready: BTreeSet<String> = in_degree
            .iter()
            .filter_map(|(name, &deg)| if deg == 0 { Some(name.clone()) } else { None })
            .collect();

        let mut order = Vec::with_capacity(self.units.len());
        while let Some(current) = ready.iter().next().cloned() {
            ready.remove(&current);
            order.push(current.clone());
            if let Some(children) = dependents.get(&current) {
                for child in children {
                    if let Some(deg) = in_degree.get_mut(child) {
                        *deg -= 1;
                        if *deg == 0 {
                            ready.insert(child.clone());
                        }
                    }
                }
            }
        }

        if order.len() != self.units.len() {
            return Err("circular dependency detected");
        }
        Ok(order)
    }

    /// Starts eager (non-socket-activated) units in topological order and marks them active.
    pub fn boot_all(
        &mut self,
        now_ms: u64,
        next_pid: &mut u32,
    ) -> Result<Vec<String>, &'static str> {
        let order = self.compute_boot_order()?;
        let mut started = Vec::new();
        for name in order {
            let is_socket = self
                .units
                .get(&name)
                .map(|u| u.spec.socket_port.is_some())
                .unwrap_or(false);
            if is_socket {
                continue;
            }
            let pid = *next_pid;
            *next_pid = next_pid.saturating_add(1);
            self.start_service(&name, now_ms, pid)?;
            self.mark_active(&name, now_ms)?;
            started.push(name);
        }
        Ok(started)
    }

    /// Transitions a unit to [`ServiceState::Starting`] after verifying all `requires` are serving.
    pub fn start_service(&mut self, name: &str, now_ms: u64, pid: u32) -> Result<(), &'static str> {
        let required: Vec<String> = self
            .units
            .get(name)
            .ok_or("service unit not found")?
            .spec
            .requires
            .clone();

        for req in &required {
            let dep = self
                .units
                .get(req)
                .ok_or("missing required dependency")?;
            if !matches!(
                dep.state,
                ServiceState::Active | ServiceState::Reloading | ServiceState::Degraded
            ) {
                return Err("required dependency is not active");
            }
        }

        let unit = self.units.get_mut(name).ok_or("service unit not found")?;
        if !can_transition(unit.state, ServiceState::Starting) {
            return Err("invalid state transition to Starting");
        }
        unit.state = ServiceState::Starting;
        unit.active_pid = Some(pid);
        unit.started_at_ms = now_ms;
        unit.last_heartbeat_ms = now_ms;
        unit.next_restart_ms = None;
        unit.activations = unit.activations.saturating_add(1);
        Ok(())
    }

    /// Marks a starting, reloading, or degraded unit as [`ServiceState::Active`].
    pub fn mark_active(&mut self, name: &str, now_ms: u64) -> Result<(), &'static str> {
        let unit = self.units.get_mut(name).ok_or("service unit not found")?;
        if !can_transition(unit.state, ServiceState::Active) {
            return Err("invalid state transition to Active");
        }
        unit.state = ServiceState::Active;
        unit.last_heartbeat_ms = unit.last_heartbeat_ms.max(now_ms);
        unit.last_exit_code = None;
        Ok(())
    }

    /// Begins an in-place configuration reload on an active or degraded unit.
    pub fn begin_reload(&mut self, name: &str, now_ms: u64) -> Result<(), &'static str> {
        let unit = self.units.get_mut(name).ok_or("service unit not found")?;
        if !can_transition(unit.state, ServiceState::Reloading) {
            return Err("invalid state transition to Reloading");
        }
        unit.state = ServiceState::Reloading;
        unit.reloads = unit.reloads.saturating_add(1);
        unit.last_heartbeat_ms = unit.last_heartbeat_ms.max(now_ms);
        Ok(())
    }

    /// Marks a running unit as [`ServiceState::Degraded`].
    pub fn mark_degraded(&mut self, name: &str, now_ms: u64) -> Result<(), &'static str> {
        let unit = self.units.get_mut(name).ok_or("service unit not found")?;
        if !can_transition(unit.state, ServiceState::Degraded) {
            return Err("invalid state transition to Degraded");
        }
        unit.state = ServiceState::Degraded;
        unit.last_heartbeat_ms = unit.last_heartbeat_ms.max(now_ms);
        Ok(())
    }

    /// Stops a unit explicitly without scheduling an automatic restart.
    pub fn stop_service(&mut self, name: &str, now_ms: u64) -> Result<(), &'static str> {
        let unit = self.units.get_mut(name).ok_or("service unit not found")?;
        if !can_transition(unit.state, ServiceState::Stopped) {
            return Err("invalid state transition to Stopped");
        }
        unit.state = ServiceState::Stopped;
        unit.active_pid = None;
        unit.next_restart_ms = None;
        unit.last_heartbeat_ms = unit.last_heartbeat_ms.max(now_ms);
        Ok(())
    }

    /// Records a service process exit and returns `Some(restart_at_ms)` if a backoff restart is scheduled.
    pub fn report_exit(
        &mut self,
        name: &str,
        exit_code: i32,
        now_ms: u64,
    ) -> Result<Option<u64>, &'static str> {
        let base_ms = self.backoff_base_ms;
        let unit = self.units.get_mut(name).ok_or("service unit not found")?;
        let target = if exit_code == 0 {
            ServiceState::Stopped
        } else {
            ServiceState::Failed
        };
        if !can_transition(unit.state, target) {
            return Err("invalid state transition on exit");
        }
        unit.state = target;
        unit.active_pid = None;
        unit.last_exit_code = Some(exit_code);
        unit.last_heartbeat_ms = unit.last_heartbeat_ms.max(now_ms);

        let should_restart = match unit.spec.restart_policy {
            RestartPolicy::Never => false,
            RestartPolicy::OnFailure => exit_code != 0,
            RestartPolicy::Always => true,
        };
        Ok(schedule_restart(unit, should_restart, base_ms, now_ms))
    }

    /// Records a watchdog heartbeat for a running service unit.
    pub fn heartbeat(&mut self, name: &str, now_ms: u64) -> Result<(), &'static str> {
        let unit = self.units.get_mut(name).ok_or("service unit not found")?;
        if !matches!(
            unit.state,
            ServiceState::Starting
                | ServiceState::Active
                | ServiceState::Reloading
                | ServiceState::Degraded
        ) {
            return Err("cannot record heartbeat for non-running service");
        }
        unit.last_heartbeat_ms = unit.last_heartbeat_ms.max(now_ms);
        Ok(())
    }

    /// Sweeps running units for expired watchdog deadlines (`now_ms - last_heartbeat_ms > timeout_ms`).
    ///
    /// Expired units transition to [`ServiceState::Failed`] and schedule exponential backoff
    /// restarts when permitted by their restart policy and budget.
    pub fn check_watchdogs(&mut self, now_ms: u64) -> Vec<String> {
        let base_ms = self.backoff_base_ms;
        let mut tripped = Vec::new();
        for (name, unit) in &mut self.units {
            if unit.spec.watchdog_timeout_ms == 0 {
                continue;
            }
            if !matches!(
                unit.state,
                ServiceState::Starting
                    | ServiceState::Active
                    | ServiceState::Reloading
                    | ServiceState::Degraded
            ) {
                continue;
            }
            if now_ms.saturating_sub(unit.last_heartbeat_ms) > unit.spec.watchdog_timeout_ms {
                unit.watchdog_trips = unit.watchdog_trips.saturating_add(1);
                unit.active_pid = None;
                unit.state = ServiceState::Failed;
                let should_restart = matches!(
                    unit.spec.restart_policy,
                    RestartPolicy::OnFailure | RestartPolicy::Always
                );
                let _ = schedule_restart(unit, should_restart, base_ms, now_ms);
                tripped.push(name.clone());
            }
        }
        tripped
    }

    /// Performs idempotent on-demand socket activation for the service bound to `port`.
    ///
    /// An `Inactive` or `Stopped` unit transitions to `Starting`; an already-running unit
    /// returns `Ok(name)` without incrementing activations.
    pub fn trigger_socket_activation(
        &mut self,
        port: u16,
        now_ms: u64,
        pid: u32,
    ) -> Result<String, &'static str> {
        let name = self
            .socket_index
            .get(&port)
            .cloned()
            .ok_or("no service bound to socket port")?;

        let state = self.units.get(&name).ok_or("service unit not found")?.state;
        match state {
            ServiceState::Inactive | ServiceState::Stopped => {
                self.start_service(&name, now_ms, pid)?;
                Ok(name)
            }
            ServiceState::Starting
            | ServiceState::Active
            | ServiceState::Reloading
            | ServiceState::Degraded => Ok(name),
            ServiceState::Failed => Err("service is failed; reset or restart explicitly"),
        }
    }

    /// Returns unit names whose scheduled backoff restart timestamp is due at `now_ms`.
    pub fn due_restarts(&self, now_ms: u64) -> Vec<String> {
        self.units
            .iter()
            .filter_map(|(name, unit)| match unit.next_restart_ms {
                Some(ts) if now_ms >= ts => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    /// Launches all due backoff restarts whose hard dependencies are active.
    pub fn run_due_restarts(&mut self, now_ms: u64, next_pid: &mut u32) -> Vec<String> {
        let due = self.due_restarts(now_ms);
        let mut started = Vec::new();
        for name in due {
            let pid = *next_pid;
            if self.start_service(&name, now_ms, pid).is_ok() {
                *next_pid = next_pid.saturating_add(1);
                started.push(name);
            }
        }
        started
    }

    /// Clears a unit's `Failed` state and resets its restart attempt counter.
    pub fn reset_failed(&mut self, name: &str) -> Result<(), &'static str> {
        let unit = self.units.get_mut(name).ok_or("service unit not found")?;
        if unit.state != ServiceState::Failed {
            return Err("service is not in Failed state");
        }
        unit.state = ServiceState::Inactive;
        unit.restart_attempts = 0;
        unit.next_restart_ms = None;
        unit.last_exit_code = None;
        Ok(())
    }

    /// Returns the current lifecycle state of `name`, if registered.
    pub fn unit_state(&self, name: &str) -> Option<ServiceState> {
        self.units.get(name).map(|u| u.state)
    }

    /// Returns a full runtime snapshot of `name`, if registered.
    pub fn unit_info(&self, name: &str) -> Option<ServiceStatus> {
        let u = self.units.get(name)?;
        Some(ServiceStatus {
            name: u.spec.name.clone(),
            state: u.state,
            cgroup_name: u.spec.cgroup_name.clone(),
            socket_port: u.spec.socket_port,
            active_pid: u.active_pid,
            restart_attempts: u.restart_attempts,
            max_restarts: u.spec.max_restarts,
            next_restart_ms: u.next_restart_ms,
            started_at_ms: u.started_at_ms,
            last_heartbeat_ms: u.last_heartbeat_ms,
            activations: u.activations,
            reloads: u.reloads,
            watchdog_trips: u.watchdog_trips,
            last_exit_code: u.last_exit_code,
        })
    }

    /// Returns the number of registered service units.
    pub fn len(&self) -> usize {
        self.units.len()
    }

    /// Returns `true` when no service units are registered.
    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }
}

fn schedule_restart(
    unit: &mut ServiceUnit,
    should_restart: bool,
    base_ms: u64,
    now_ms: u64,
) -> Option<u64> {
    if !should_restart || unit.restart_attempts >= unit.spec.max_restarts {
        unit.next_restart_ms = None;
        return None;
    }
    let delay = backoff_delay_ms(base_ms, unit.restart_attempts);
    unit.restart_attempts = unit.restart_attempts.saturating_add(1);
    let restart_at = now_ms.saturating_add(delay);
    unit.next_restart_ms = Some(restart_at);
    Some(restart_at)
}

fn spec(
    name: &str,
    after: &[&str],
    requires: &[&str],
    socket_port: Option<u16>,
    restart_policy: RestartPolicy,
    watchdog_timeout_ms: u64,
    max_restarts: u32,
    cgroup: &str,
) -> ServiceUnitSpec {
    ServiceUnitSpec {
        name: name.to_string(),
        after: after.iter().map(|s| (*s).to_string()).collect(),
        requires: requires.iter().map(|s| (*s).to_string()).collect(),
        socket_port,
        restart_policy,
        watchdog_timeout_ms,
        max_restarts,
        cgroup_name: cgroup.to_string(),
    }
}

/// Self-test covering DAG ordering, cycle/validation rejection, lifecycle transitions,
/// socket activation, exponential backoff restart scheduling, and watchdog sweeps.
pub fn launchd_selftest() -> bool {
    let mut sup = ServiceSupervisor::with_backoff_base_ms(100);
    if sup
        .register_unit(spec(
            "dbus",
            &[],
            &[],
            None,
            RestartPolicy::OnFailure,
            1000,
            3,
            "system/dbus",
        ))
        .is_err()
    {
        return false;
    }
    if sup
        .register_unit(spec(
            "netd",
            &["dbus", "missing-weak-after"],
            &["dbus"],
            None,
            RestartPolicy::Always,
            500,
            10,
            "system/netd",
        ))
        .is_err()
    {
        return false;
    }
    if sup
        .register_unit(spec(
            "sshd",
            &["netd"],
            &["netd"],
            Some(22),
            RestartPolicy::OnFailure,
            0,
            2,
            "system/sshd",
        ))
        .is_err()
    {
        return false;
    }
    if sup
        .register_unit(spec(
            "logd",
            &["dbus"],
            &[],
            None,
            RestartPolicy::Never,
            0,
            0,
            "system/logd",
        ))
        .is_err()
    {
        return false;
    }

    // Duplicate port, duplicate name, and self-dependency must be rejected.
    if sup
        .register_unit(spec(
            "dup-port",
            &[],
            &[],
            Some(22),
            RestartPolicy::Never,
            0,
            0,
            "system/dup",
        ))
        .is_ok()
    {
        return false;
    }
    if sup
        .register_unit(spec(
            "dbus",
            &[],
            &[],
            None,
            RestartPolicy::Never,
            0,
            0,
            "system/dbus",
        ))
        .is_ok()
    {
        return false;
    }
    if sup
        .register_unit(spec(
            "self-dep",
            &["self-dep"],
            &[],
            None,
            RestartPolicy::Never,
            0,
            0,
            "system/self",
        ))
        .is_ok()
    {
        return false;
    }

    // Topological boot order must place dbus before logd and netd, and netd before sshd.
    let order = match sup.compute_boot_order() {
        Ok(v) => v,
        Err(_) => return false,
    };
    if order != ["dbus", "logd", "netd", "sshd"] {
        return false;
    }

    // Circular dependency must be rejected.
    let mut cyclic = ServiceSupervisor::new();
    if cyclic
        .register_unit(spec(
            "a",
            &["c"],
            &[],
            None,
            RestartPolicy::Never,
            0,
            0,
            "c/a",
        ))
        .is_err()
        || cyclic
            .register_unit(spec(
                "b",
                &[],
                &["a"],
                None,
                RestartPolicy::Never,
                0,
                0,
                "c/b",
            ))
            .is_err()
        || cyclic
            .register_unit(spec(
                "c",
                &[],
                &["b"],
                None,
                RestartPolicy::Never,
                0,
                0,
                "c/c",
            ))
            .is_err()
    {
        return false;
    }
    if cyclic.compute_boot_order().is_ok() {
        return false;
    }

    // Missing hard `requires` dependency must fail DAG planning.
    let mut missing_req = ServiceSupervisor::new();
    if missing_req
        .register_unit(spec(
            "orphan",
            &[],
            &["nonexistent"],
            None,
            RestartPolicy::Never,
            0,
            0,
            "c/orphan",
        ))
        .is_err()
    {
        return false;
    }
    if missing_req.compute_boot_order().is_ok() {
        return false;
    }

    // Illegal transition check: Inactive -> Active must fail.
    if sup.mark_active("sshd", 10).is_ok() {
        return false;
    }

    // Eager boot leaves socket-activated sshd Inactive.
    let mut next_pid = 100u32;
    let booted = match sup.boot_all(1000, &mut next_pid) {
        Ok(v) => v,
        Err(_) => return false,
    };
    if booted != ["dbus", "logd", "netd"] {
        return false;
    }
    if sup.unit_state("sshd") != Some(ServiceState::Inactive) {
        return false;
    }

    // Full lifecycle transitions on logd.
    if sup.begin_reload("logd", 1050).is_err()
        || sup.unit_state("logd") != Some(ServiceState::Reloading)
        || sup.mark_degraded("logd", 1060).is_err()
        || sup.unit_state("logd") != Some(ServiceState::Degraded)
        || sup.mark_active("logd", 1070).is_err()
        || sup.unit_state("logd") != Some(ServiceState::Active)
        || sup.stop_service("logd", 1080).is_err()
        || sup.unit_state("logd") != Some(ServiceState::Stopped)
    {
        return false;
    }

    // Socket activation on port 22 is idempotent once started.
    if sup.trigger_socket_activation(9999, 1100, 200).is_ok() {
        return false;
    }
    match sup.trigger_socket_activation(22, 1100, 200) {
        Ok(ref name) if name == "sshd" => {}
        _ => return false,
    }
    if sup.unit_state("sshd") != Some(ServiceState::Starting) {
        return false;
    }
    if sup.trigger_socket_activation(22, 1105, 201).is_err() {
        return false;
    }
    let sshd_info = match sup.unit_info("sshd") {
        Some(info) => info,
        None => return false,
    };
    if sshd_info.active_pid != Some(200) || sshd_info.activations != 1 {
        return false;
    }
    if sup.mark_active("sshd", 1110).is_err() {
        return false;
    }

    // RestartPolicy::Never must not schedule restart even on failure exit.
    if sup.start_service("logd", 1200, 202).is_err()
        || sup.mark_active("logd", 1210).is_err()
    {
        return false;
    }
    match sup.report_exit("logd", 1, 1220) {
        Ok(None) => {}
        _ => return false,
    }

    // Exponential backoff cap verification: base << attempts.min(6).
    let expected_delays = [100u64, 200, 400, 800, 1600, 3200, 6400, 6400];
    for (attempt, &expected) in expected_delays.iter().enumerate() {
        if backoff_delay_ms(100, attempt as u32) != expected {
            return false;
        }
    }

    // RestartPolicy::Always restarts on clean exit (0) with backoff; explicit stop does not.
    match sup.report_exit("netd", 0, 2000) {
        Ok(Some(2100)) => {}
        _ => return false,
    }
    if !sup.due_restarts(2099).is_empty() {
        return false;
    }
    let restarted = sup.run_due_restarts(2100, &mut next_pid);
    if restarted != ["netd"] || sup.mark_active("netd", 2110).is_err() {
        return false;
    }
    // Second restart delay must be 200 ms.
    match sup.report_exit("netd", 137, 2200) {
        Ok(Some(2400)) => {}
        _ => return false,
    }
    if sup.run_due_restarts(2400, &mut next_pid) != ["netd"]
        || sup.mark_active("netd", 2410).is_err()
    {
        return false;
    }
    if sup.stop_service("netd", 2450).is_err() || !sup.due_restarts(99999).is_empty() {
        return false;
    }
    if sup.start_service("netd", 2500, 300).is_err() || sup.mark_active("netd", 2510).is_err() {
        return false;
    }

    // Watchdog sweep: dbus heartbeat refreshed at 3000 survives; netd stale since 2510 (>500ms) trips.
    if sup.heartbeat("dbus", 3000).is_err() {
        return false;
    }
    let tripped = sup.check_watchdogs(3100);
    if tripped != ["netd"] {
        return false;
    }
    if sup.unit_state("dbus") != Some(ServiceState::Active)
        || sup.unit_state("netd") != Some(ServiceState::Failed)
    {
        return false;
    }
    let netd_info = match sup.unit_info("netd") {
        Some(info) => info,
        None => return false,
    };
    if netd_info.watchdog_trips != 1 || netd_info.next_restart_ms != Some(3500) {
        return false;
    }

    // Bring netd back online at its scheduled restart deadline before testing sshd exhaustion.
    if sup.run_due_restarts(3500, &mut next_pid) != ["netd"]
        || sup.mark_active("netd", 3510).is_err()
    {
        return false;
    }

    // Exhausting max_restarts (2) on sshd stops scheduling further restarts.
    if !matches!(sup.report_exit("sshd", 2, 4000), Ok(Some(4100)))
        || sup.run_due_restarts(4100, &mut next_pid) != ["sshd"]
        || !matches!(sup.report_exit("sshd", 2, 4200), Ok(Some(4400)))
        || sup.run_due_restarts(4400, &mut next_pid) != ["sshd"]
        || !matches!(sup.report_exit("sshd", 2, 4500), Ok(None))
    {
        return false;
    }
    if sup.trigger_socket_activation(22, 4600, 999).is_ok() {
        return false;
    }
    if sup.reset_failed("sshd").is_err()
        || sup.unit_state("sshd") != Some(ServiceState::Inactive)
    {
        return false;
    }
    let reset_info = match sup.unit_info("sshd") {
        Some(info) => info,
        None => return false,
    };
    reset_info.restart_attempts == 0
}
