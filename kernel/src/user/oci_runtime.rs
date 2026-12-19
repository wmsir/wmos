//! OCI Runtime Spec v1.1 Container Engine (`user/oci_runtime.rs`).
//!
//! Pure-Rust `#![no_std]` (plus `alloc`) container specification parser,
//! layered overlay rootfs backed by `wmos_core::tar_vfs` with copy-up and
//! `.wh.` / `.wh..wh..opq` whiteout semantics, and strict lifecycle state machine.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;
use wmos_core::tar_vfs::{
    build_ustar_archive, iter_ustar_archive, TarEntryKind, TarError, TarInput,
};

/// Negated Linux errno value for permission denied (read-only rootfs writes).
#[allow(dead_code)]
pub const EACCES: i64 = -13;

const WHITEOUT_PREFIX: &str = ".wh.";
const OPAQUE_WHITEOUT: &str = ".wh..wh..opq";
const MAX_CONTAINER_ID_LEN: usize = 128;
const MAX_JSON_DEPTH: usize = 32;

/// OCI Runtime Spec v1.1 Linux namespace kinds.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OciNamespace {
    Pid,
    Network,
    Mount,
    Ipc,
    Uts,
    User,
    Cgroup,
    Time,
}

#[allow(dead_code)]
impl OciNamespace {
    /// Parses a canonical OCI namespace type string.
    pub fn from_oci_str(s: &str) -> Result<Self, OciError> {
        match s {
            "pid" => Ok(Self::Pid),
            "network" => Ok(Self::Network),
            "mount" => Ok(Self::Mount),
            "ipc" => Ok(Self::Ipc),
            "uts" => Ok(Self::Uts),
            "user" => Ok(Self::User),
            "cgroup" => Ok(Self::Cgroup),
            "time" => Ok(Self::Time),
            _ => Err(OciError::InvalidNamespace),
        }
    }

    /// Returns the canonical OCI namespace type string.
    pub const fn as_oci_str(self) -> &'static str {
        match self {
            Self::Pid => "pid",
            Self::Network => "network",
            Self::Mount => "mount",
            Self::Ipc => "ipc",
            Self::Uts => "uts",
            Self::User => "user",
            Self::Cgroup => "cgroup",
            Self::Time => "time",
        }
    }
}

/// Container lifecycle states enforcing `Created -> Running -> Paused -> Stopped -> Deleted`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerState {
    Created,
    Running,
    Paused,
    Stopped,
    Deleted,
}

/// Errors produced by OCI bundle parsing, overlayfs operations, and lifecycle transitions.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OciError {
    InvalidJson,
    InvalidSpec,
    InvalidNamespace,
    InvalidPath,
    UnsafeTarPath,
    Tar(TarError),
    ReadOnlyRootfs,
    NotFound,
    IsADirectory,
    NotADirectory,
    AlreadyExists,
    InvalidTransition {
        from: ContainerState,
        to: ContainerState,
    },
    ContainerDeleted,
    MemoryLimitExceeded,
    PidLimitExceeded,
    SyscallDenied,
}

#[allow(dead_code)]
impl OciError {
    /// Maps an OCI runtime error to a negative Linux errno value.
    pub const fn errno(self) -> i64 {
        match self {
            Self::ReadOnlyRootfs => EACCES,
            Self::SyscallDenied => -1, // EPERM
            Self::NotFound => -2,      // ENOENT
            Self::PidLimitExceeded => -11, // EAGAIN
            Self::MemoryLimitExceeded => -12, // ENOMEM
            Self::AlreadyExists => -17, // EEXIST
            Self::NotADirectory => -20, // ENOTDIR
            Self::IsADirectory => -21, // EISDIR
            Self::InvalidJson
            | Self::InvalidSpec
            | Self::InvalidNamespace
            | Self::InvalidPath
            | Self::UnsafeTarPath
            | Self::Tar(_)
            | Self::InvalidTransition { .. }
            | Self::ContainerDeleted => -22, // EINVAL
        }
    }
}

/// Parsed OCI Runtime Spec v1.1 container configuration descriptor.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OciContainerSpec {
    pub oci_version: String,
    pub container_id: String,
    pub hostname: String,
    pub args: Vec<String>,
    pub env: Vec<String>,
    pub readonly_rootfs: bool,
    pub memory_limit_bytes: u64,
    pub cpu_quota_us: u64,
    pub pid_limit: u32,
    pub namespaces: Vec<OciNamespace>,
    pub allowed_syscalls: Vec<String>,
}

#[allow(dead_code)]
impl OciContainerSpec {
    /// Validates required OCI descriptor fields and safety invariants.
    pub fn validate(&self) -> Result<(), OciError> {
        if !self.oci_version.starts_with("1.") || self.oci_version.len() < 3 {
            return Err(OciError::InvalidSpec);
        }
        if self.container_id.is_empty()
            || self.container_id.len() > MAX_CONTAINER_ID_LEN
            || !self
                .container_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            || self.container_id == "."
            || self.container_id == ".."
        {
            return Err(OciError::InvalidSpec);
        }
        if self.hostname.is_empty() || self.hostname.as_bytes().contains(&0) {
            return Err(OciError::InvalidSpec);
        }
        if self.args.is_empty() || self.args.iter().any(|a| a.as_bytes().contains(&0)) {
            return Err(OciError::InvalidSpec);
        }
        for entry in &self.env {
            let Some((k, _)) = entry.split_once('=') else {
                return Err(OciError::InvalidSpec);
            };
            if k.is_empty() || entry.as_bytes().contains(&0) {
                return Err(OciError::InvalidSpec);
            }
        }
        if self.memory_limit_bytes == 0 || self.cpu_quota_us == 0 || self.pid_limit == 0 {
            return Err(OciError::InvalidSpec);
        }
        if self
            .allowed_syscalls
            .iter()
            .any(|s| s.is_empty() || s.as_bytes().contains(&0))
        {
            return Err(OciError::InvalidSpec);
        }
        Ok(())
    }

    /// Returns `true` when `syscall` is explicitly present in the allowlist.
    pub fn allows_syscall(&self, syscall: &str) -> bool {
        self.allowed_syscalls.iter().any(|s| s == syscall)
    }
}

/// File node stored inside an overlay layer.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayNode {
    File { data: Vec<u8>, mode: u32 },
    Directory { mode: u32 },
    Symlink { target: String, mode: u32 },
}

#[derive(Clone, Debug, Default)]
struct OverlayLayer {
    entries: BTreeMap<String, OverlayNode>,
    whiteouts: BTreeSet<String>,
    opaque_dirs: BTreeSet<String>,
}

impl OverlayLayer {
    fn from_tar(archive: &[u8]) -> Result<Self, OciError> {
        let mut layer = Self::default();
        for item in iter_ustar_archive(archive) {
            let entry = item.map_err(OciError::Tar)?;
            if !entry.is_safe_relative_path() {
                return Err(OciError::UnsafeTarPath);
            }
            let full = entry.full_path();
            let norm = normalize_path(&full)?;
            if norm.is_empty() {
                continue;
            }
            let (parent, base) = split_parent_base(&norm);
            if base == OPAQUE_WHITEOUT {
                layer.opaque_dirs.insert(String::from(parent));
                continue;
            }
            if let Some(target_name) = base.strip_prefix(WHITEOUT_PREFIX) {
                if !target_name.is_empty() {
                    let target = join_path(parent, target_name);
                    layer.whiteouts.insert(target);
                }
                continue;
            }
            let node = match entry.kind {
                TarEntryKind::Directory => OverlayNode::Directory { mode: entry.mode },
                TarEntryKind::Symlink => OverlayNode::Symlink {
                    target: String::new(),
                    mode: entry.mode,
                },
                TarEntryKind::File | TarEntryKind::Other(_) => OverlayNode::File {
                    data: entry.data.to_vec(),
                    mode: entry.mode,
                },
            };
            layer.entries.insert(norm, node);
        }
        Ok(layer)
    }

    fn masks_path(&self, path: &str) -> bool {
        if self.whiteouts.contains(path) {
            return true;
        }
        let mut cur = path;
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if self.opaque_dirs.contains(parent) || self.whiteouts.contains(parent) {
                return true;
            }
            cur = parent;
        }
        self.opaque_dirs.contains("") && !path.is_empty()
    }
}

/// Isolated overlay filesystem: immutable lower tar layers + writable copy-up upper layer.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct OverlayRootfs {
    lower_layers: Vec<OverlayLayer>,
    upper: OverlayLayer,
    readonly: bool,
}

#[allow(dead_code)]
impl OverlayRootfs {
    /// Creates an empty overlay rootfs with the specified read-only policy.
    pub fn new(readonly: bool) -> Self {
        Self {
            lower_layers: Vec::new(),
            upper: OverlayLayer::default(),
            readonly,
        }
    }

    /// Mounts a POSIX USTAR archive as the next lower layer (highest-precedence lower).
    pub fn add_lower_tar(&mut self, archive: &[u8]) -> Result<(), OciError> {
        let layer = OverlayLayer::from_tar(archive)?;
        self.lower_layers.push(layer);
        Ok(())
    }

    /// Returns `true` if writes to this overlay rootfs are forbidden.
    pub const fn is_readonly(&self) -> bool {
        self.readonly
    }

    /// Resolves a normalized path from `upper`, then `lower_layers` top-to-bottom.
    fn lookup_node(&self, norm: &str) -> Option<&OverlayNode> {
        if let Some(node) = self.upper.entries.get(norm) {
            return Some(node);
        }
        if self.upper.masks_path(norm) {
            return None;
        }
        for layer in self.lower_layers.iter().rev() {
            if let Some(node) = layer.entries.get(norm) {
                return Some(node);
            }
            if layer.masks_path(norm) {
                return None;
            }
        }
        None
    }

    fn lookup_lower_node(&self, norm: &str) -> Option<&OverlayNode> {
        for layer in self.lower_layers.iter().rev() {
            if let Some(node) = layer.entries.get(norm) {
                return Some(node);
            }
            if layer.masks_path(norm) {
                return None;
            }
        }
        None
    }

    fn exists_in_any_lower(&self, norm: &str) -> bool {
        self.lookup_lower_node(norm).is_some()
    }

    fn ensure_upper_parents(&mut self, norm: &str) -> Result<(), OciError> {
        let (mut parent, _) = split_parent_base(norm);
        let mut ancestors = Vec::new();
        while !parent.is_empty() {
            ancestors.push(parent);
            let (next_p, _) = split_parent_base(parent);
            parent = next_p;
        }
        for dir in ancestors.into_iter().rev() {
            if let Some(node) = self.upper.entries.get(dir) {
                if !matches!(node, OverlayNode::Directory { .. }) {
                    return Err(OciError::NotADirectory);
                }
                continue;
            }
            let mode = match self.lookup_lower_node(dir) {
                Some(OverlayNode::Directory { mode }) => *mode,
                Some(_) => return Err(OciError::NotADirectory),
                None => 0o755,
            };
            let had_whiteout = self.upper.whiteouts.remove(dir);
            if had_whiteout {
                self.upper.opaque_dirs.insert(String::from(dir));
            }
            self.upper
                .entries
                .insert(String::from(dir), OverlayNode::Directory { mode });
        }
        Ok(())
    }

    /// Reads a regular file from the merged overlay view.
    pub fn read_file(&self, path: &str) -> Result<&[u8], OciError> {
        let norm = normalize_non_hidden_path(path)?;
        match self.lookup_node(&norm) {
            Some(OverlayNode::File { data, .. }) => Ok(data.as_slice()),
            Some(OverlayNode::Directory { .. }) => Err(OciError::IsADirectory),
            Some(OverlayNode::Symlink { .. }) => Err(OciError::InvalidPath),
            None => Err(OciError::NotFound),
        }
    }

    /// Reads a regular file directly from the immutable lower layers (bypassing upper).
    pub fn lower_read_file(&self, path: &str) -> Option<&[u8]> {
        let norm = normalize_non_hidden_path(path).ok()?;
        match self.lookup_lower_node(&norm) {
            Some(OverlayNode::File { data, .. }) => Some(data.as_slice()),
            _ => None,
        }
    }

    /// Returns `true` if `path` exists in the merged overlay view.
    pub fn exists(&self, path: &str) -> bool {
        let Ok(norm) = normalize_non_hidden_path(path) else {
            return false;
        };
        if norm.is_empty() {
            return true;
        }
        self.lookup_node(&norm).is_some()
    }

    /// Returns `true` if `path` has been copied up or created in the writable upper layer.
    pub fn is_upper_modified(&self, path: &str) -> bool {
        let Ok(norm) = normalize_non_hidden_path(path) else {
            return false;
        };
        self.upper.entries.contains_key(&norm) || self.upper.whiteouts.contains(&norm)
    }

    /// Returns the number of entries in the upper writable layer.
    pub fn upper_entry_count(&self) -> usize {
        self.upper.entries.len()
    }

    /// Returns the number of whiteout markers in the upper writable layer.
    pub fn upper_whiteout_count(&self) -> usize {
        self.upper.whiteouts.len()
    }

    /// Writes `data` to `path` via copy-up into the upper layer without mutating lower layers.
    pub fn write_file(&mut self, path: &str, data: &[u8]) -> Result<(), OciError> {
        if self.readonly {
            return Err(OciError::ReadOnlyRootfs);
        }
        let norm = normalize_non_hidden_path(path)?;
        if norm.is_empty() {
            return Err(OciError::IsADirectory);
        }
        let mode = match self.lookup_node(&norm) {
            Some(OverlayNode::Directory { .. }) => return Err(OciError::IsADirectory),
            Some(OverlayNode::File { mode, .. }) => *mode,
            Some(OverlayNode::Symlink { .. }) => return Err(OciError::InvalidPath),
            None => 0o644,
        };
        self.ensure_upper_parents(&norm)?;
        self.upper.whiteouts.remove(&norm);
        self.upper.entries.insert(
            norm,
            OverlayNode::File {
                data: data.to_vec(),
                mode,
            },
        );
        Ok(())
    }

    /// Copies up an existing file (if needed) and overwrites bytes starting at `offset`.
    pub fn write_at(&mut self, path: &str, offset: usize, data: &[u8]) -> Result<(), OciError> {
        if self.readonly {
            return Err(OciError::ReadOnlyRootfs);
        }
        let norm = normalize_non_hidden_path(path)?;
        if norm.is_empty() {
            return Err(OciError::IsADirectory);
        }
        let end = offset.checked_add(data.len()).ok_or(OciError::InvalidPath)?;
        if !self.upper.entries.contains_key(&norm) {
            let (buf, mode) = match self.lookup_lower_node(&norm) {
                Some(OverlayNode::File { data: lower, mode }) => (lower.clone(), *mode),
                Some(OverlayNode::Directory { .. }) => return Err(OciError::IsADirectory),
                Some(OverlayNode::Symlink { .. }) => return Err(OciError::InvalidPath),
                None => return Err(OciError::NotFound),
            };
            self.ensure_upper_parents(&norm)?;
            self.upper.whiteouts.remove(&norm);
            self.upper
                .entries
                .insert(norm.clone(), OverlayNode::File { data: buf, mode });
        }
        match self.upper.entries.get_mut(&norm) {
            Some(OverlayNode::File { data: upper, .. }) => {
                if end > upper.len() {
                    upper.resize(end, 0);
                }
                upper[offset..end].copy_from_slice(data);
                Ok(())
            }
            Some(OverlayNode::Directory { .. }) => Err(OciError::IsADirectory),
            _ => Err(OciError::InvalidPath),
        }
    }

    /// Creates a directory in the writable upper layer.
    pub fn mkdir(&mut self, path: &str) -> Result<(), OciError> {
        if self.readonly {
            return Err(OciError::ReadOnlyRootfs);
        }
        let norm = normalize_non_hidden_path(path)?;
        if norm.is_empty() {
            return Err(OciError::AlreadyExists);
        }
        if self.lookup_node(&norm).is_some() {
            return Err(OciError::AlreadyExists);
        }
        self.ensure_upper_parents(&norm)?;
        let had_whiteout = self.upper.whiteouts.remove(&norm);
        if had_whiteout {
            self.upper.opaque_dirs.insert(norm.clone());
        }
        self.upper
            .entries
            .insert(norm, OverlayNode::Directory { mode: 0o755 });
        Ok(())
    }

    /// Removes a file or directory from the merged view, inserting a `.wh.` whiteout if in lower.
    pub fn remove(&mut self, path: &str) -> Result<(), OciError> {
        if self.readonly {
            return Err(OciError::ReadOnlyRootfs);
        }
        let norm = normalize_non_hidden_path(path)?;
        if norm.is_empty() {
            return Err(OciError::InvalidPath);
        }
        let exists_merged = self.lookup_node(&norm).is_some();
        if !exists_merged {
            return Err(OciError::NotFound);
        }
        let prefix = {
            let mut p = String::with_capacity(norm.len() + 1);
            p.push_str(&norm);
            p.push('/');
            p
        };
        let to_remove: Vec<String> = self
            .upper
            .entries
            .keys()
            .filter(|k| k.as_str() == norm.as_str() || k.starts_with(&prefix))
            .cloned()
            .collect();
        for key in to_remove {
            self.upper.entries.remove(&key);
        }
        if self.exists_in_any_lower(&norm) {
            self.upper.whiteouts.insert(norm);
        }
        Ok(())
    }

    /// Lists visible direct child names under `dir` (whiteout markers are never exposed).
    pub fn list_dir(&self, dir: &str) -> Result<Vec<String>, OciError> {
        let norm = normalize_non_hidden_path(dir)?;
        if !norm.is_empty() {
            match self.lookup_node(&norm) {
                Some(OverlayNode::Directory { .. }) => {}
                Some(_) => return Err(OciError::NotADirectory),
                None => return Err(OciError::NotFound),
            }
        }
        let mut names = BTreeSet::new();
        let mut hidden = BTreeSet::new();
        let mut dir_opaque = false;

        let mut layers: Vec<&OverlayLayer> = Vec::with_capacity(self.lower_layers.len() + 1);
        layers.push(&self.upper);
        for lower in self.lower_layers.iter().rev() {
            layers.push(lower);
        }

        for layer in layers {
            if dir_opaque {
                break;
            }
            for key in layer.entries.keys() {
                if let Some(child) = direct_child(key, &norm) {
                    if !hidden.contains(child) {
                        names.insert(String::from(child));
                    }
                }
            }
            for wh in &layer.whiteouts {
                if let Some(child) = direct_child(wh, &norm) {
                    if !names.contains(child) {
                        hidden.insert(String::from(child));
                    }
                }
            }
            if layer.opaque_dirs.contains(&norm) {
                dir_opaque = true;
            }
        }

        Ok(names.into_iter().collect())
    }
}

/// Container instance binding an OCI spec, overlay rootfs, and lifecycle state machine.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct OciContainer {
    spec: OciContainerSpec,
    state: ContainerState,
    rootfs: OverlayRootfs,
    exit_code: Option<i32>,
    active_pids: u32,
    memory_used_bytes: u64,
}

#[allow(dead_code)]
impl OciContainer {
    /// Creates a container in `Created` state with mounted lower USTAR layers.
    pub fn create(spec: OciContainerSpec, lower_tars: &[&[u8]]) -> Result<Self, OciError> {
        spec.validate()?;
        let mut rootfs = OverlayRootfs::new(spec.readonly_rootfs);
        for tar in lower_tars {
            rootfs.add_lower_tar(tar)?;
        }
        Ok(Self {
            spec,
            state: ContainerState::Created,
            rootfs,
            exit_code: None,
            active_pids: 0,
            memory_used_bytes: 0,
        })
    }

    /// Parses an OCI `config.json` document and creates a container in `Created` state.
    pub fn from_json(config_json: &str, lower_tars: &[&[u8]]) -> Result<Self, OciError> {
        let spec = parse_oci_config_json(config_json)?;
        Self::create(spec, lower_tars)
    }

    pub const fn state(&self) -> ContainerState {
        self.state
    }

    pub const fn spec(&self) -> &OciContainerSpec {
        &self.spec
    }

    pub const fn rootfs(&self) -> &OverlayRootfs {
        &self.rootfs
    }

    pub const fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    pub const fn active_pids(&self) -> u32 {
        self.active_pids
    }

    pub const fn memory_used_bytes(&self) -> u64 {
        self.memory_used_bytes
    }

    /// Transitions `Created -> Running`.
    pub fn start(&mut self) -> Result<(), OciError> {
        if self.state != ContainerState::Created {
            return Err(OciError::InvalidTransition {
                from: self.state,
                to: ContainerState::Running,
            });
        }
        self.state = ContainerState::Running;
        self.active_pids = 1;
        Ok(())
    }

    /// Transitions `Running -> Paused`.
    pub fn pause(&mut self) -> Result<(), OciError> {
        if self.state != ContainerState::Running {
            return Err(OciError::InvalidTransition {
                from: self.state,
                to: ContainerState::Paused,
            });
        }
        self.state = ContainerState::Paused;
        Ok(())
    }

    /// Transitions `Paused -> Running`.
    pub fn resume(&mut self) -> Result<(), OciError> {
        if self.state != ContainerState::Paused {
            return Err(OciError::InvalidTransition {
                from: self.state,
                to: ContainerState::Running,
            });
        }
        self.state = ContainerState::Running;
        Ok(())
    }

    /// Transitions `Running | Paused -> Stopped`.
    pub fn stop(&mut self, exit_code: i32) -> Result<(), OciError> {
        if !matches!(self.state, ContainerState::Running | ContainerState::Paused) {
            return Err(OciError::InvalidTransition {
                from: self.state,
                to: ContainerState::Stopped,
            });
        }
        self.state = ContainerState::Stopped;
        self.exit_code = Some(exit_code);
        self.active_pids = 0;
        Ok(())
    }

    /// Transitions `Stopped -> Deleted` and drops writable upper state.
    pub fn delete(&mut self) -> Result<(), OciError> {
        if self.state != ContainerState::Stopped {
            return Err(OciError::InvalidTransition {
                from: self.state,
                to: ContainerState::Deleted,
            });
        }
        self.state = ContainerState::Deleted;
        self.rootfs.upper = OverlayLayer::default();
        self.memory_used_bytes = 0;
        Ok(())
    }

    /// Reads a file from the container overlay rootfs.
    pub fn read_file(&self, path: &str) -> Result<&[u8], OciError> {
        if self.state == ContainerState::Deleted {
            return Err(OciError::ContainerDeleted);
        }
        self.rootfs.read_file(path)
    }

    /// Writes a file via copy-up into the container overlay rootfs.
    pub fn write_file(&mut self, path: &str, data: &[u8]) -> Result<(), OciError> {
        if self.state == ContainerState::Deleted {
            return Err(OciError::ContainerDeleted);
        }
        if self.spec.readonly_rootfs {
            return Err(OciError::ReadOnlyRootfs);
        }
        let prev_upper_len = match normalize_non_hidden_path(path) {
            Ok(norm) => match self.rootfs.upper.entries.get(&norm) {
                Some(OverlayNode::File { data: existing, .. }) => existing.len() as u64,
                _ => 0,
            },
            Err(_) => 0,
        };
        let next_mem = self
            .memory_used_bytes
            .saturating_sub(prev_upper_len)
            .checked_add(data.len() as u64)
            .ok_or(OciError::MemoryLimitExceeded)?;
        if next_mem > self.spec.memory_limit_bytes {
            return Err(OciError::MemoryLimitExceeded);
        }
        self.rootfs.write_file(path, data)?;
        self.memory_used_bytes = next_mem;
        Ok(())
    }

    /// Deletes a file or directory in the container overlay rootfs using whiteout markers.
    pub fn remove_file(&mut self, path: &str) -> Result<(), OciError> {
        if self.state == ContainerState::Deleted {
            return Err(OciError::ContainerDeleted);
        }
        if self.spec.readonly_rootfs {
            return Err(OciError::ReadOnlyRootfs);
        }
        self.rootfs.remove(path)
    }

    /// Checks whether `syscall` is permitted by the container's OCI seccomp allowlist.
    pub fn check_syscall(&self, syscall: &str) -> Result<(), OciError> {
        if self.state == ContainerState::Deleted {
            return Err(OciError::ContainerDeleted);
        }
        if self.spec.allows_syscall(syscall) {
            Ok(())
        } else {
            Err(OciError::SyscallDenied)
        }
    }

    /// Reserves a PID slot inside the running container, enforcing `pid_limit`.
    pub fn spawn_pid(&mut self) -> Result<u32, OciError> {
        if self.state != ContainerState::Running {
            return Err(OciError::InvalidTransition {
                from: self.state,
                to: ContainerState::Running,
            });
        }
        let next = self
            .active_pids
            .checked_add(1)
            .ok_or(OciError::PidLimitExceeded)?;
        if next > self.spec.pid_limit {
            return Err(OciError::PidLimitExceeded);
        }
        self.active_pids = next;
        Ok(next)
    }

    /// Accounts `bytes` against the container's `memory_limit_bytes` cgroup limit.
    pub fn allocate_memory(&mut self, bytes: u64) -> Result<(), OciError> {
        if self.state != ContainerState::Running {
            return Err(OciError::InvalidTransition {
                from: self.state,
                to: ContainerState::Running,
            });
        }
        let next = self
            .memory_used_bytes
            .checked_add(bytes)
            .ok_or(OciError::MemoryLimitExceeded)?;
        if next > self.spec.memory_limit_bytes {
            return Err(OciError::MemoryLimitExceeded);
        }
        self.memory_used_bytes = next;
        Ok(())
    }
}

// ============================================================================
// Path Helpers
// ============================================================================

fn normalize_path(path: &str) -> Result<String, OciError> {
    if path.as_bytes().contains(&0) {
        return Err(OciError::InvalidPath);
    }
    let mut parts = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            return Err(OciError::InvalidPath);
        }
        parts.push(comp);
    }
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(part);
    }
    Ok(out)
}

fn normalize_non_hidden_path(path: &str) -> Result<String, OciError> {
    let norm = normalize_path(path)?;
    if norm.split('/').any(|c| c.starts_with(WHITEOUT_PREFIX)) {
        return Err(OciError::InvalidPath);
    }
    Ok(norm)
}

fn split_parent_base(norm: &str) -> (&str, &str) {
    match norm.rsplit_once('/') {
        Some((parent, base)) => (parent, base),
        None => ("", norm),
    }
}

fn join_path(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        String::from(child)
    } else {
        let mut out = String::with_capacity(parent.len() + 1 + child.len());
        out.push_str(parent);
        out.push('/');
        out.push_str(child);
        out
    }
}

fn direct_child<'a>(entry_path: &'a str, dir: &str) -> Option<&'a str> {
    let rest = if dir.is_empty() {
        entry_path
    } else {
        entry_path.strip_prefix(dir)?.strip_prefix('/')?
    };
    if rest.is_empty() {
        return None;
    }
    match rest.split_once('/') {
        Some((child, _)) => Some(child),
        None => Some(rest),
    }
}

// ============================================================================
// Integer-only Minimal JSON Parser for OCI `config.json`
// ============================================================================

#[derive(Clone, Debug)]
enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn get(&self, key: &str) -> Option<&JsonValue> {
        let Self::Object(entries) = self else {
            return None;
        };
        entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Int(v) if *v >= 0 => Some(*v as u64),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    src: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            src: input.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len()
            && matches!(self.src[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn expect_byte(&mut self, b: u8) -> Result<(), OciError> {
        if self.peek() == Some(b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(OciError::InvalidJson)
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, OciError> {
        self.skip_ws();
        let Some(ch) = self.peek() else {
            return Err(OciError::InvalidJson);
        };
        match ch {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::Str),
            b't' => self.parse_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.parse_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.parse_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_int().map(JsonValue::Int),
            _ => Err(OciError::InvalidJson),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, OciError> {
        if self.src.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(OciError::InvalidJson)
        }
    }

    fn parse_int(&mut self) -> Result<i64, OciError> {
        let neg = if self.peek() == Some(b'-') {
            self.pos += 1;
            true
        } else {
            false
        };
        let start = self.pos;
        let mut acc: u64 = 0;
        while let Some(b) = self.peek() {
            if !b.is_ascii_digit() {
                break;
            }
            acc = acc
                .checked_mul(10)
                .and_then(|v| v.checked_add((b - b'0') as u64))
                .ok_or(OciError::InvalidJson)?;
            self.pos += 1;
        }
        if self.pos == start {
            return Err(OciError::InvalidJson);
        }
        if neg {
            if acc > (i64::MAX as u64) + 1 {
                return Err(OciError::InvalidJson);
            }
            if acc == (i64::MAX as u64) + 1 {
                Ok(i64::MIN)
            } else {
                Ok(-(acc as i64))
            }
        } else {
            i64::try_from(acc).map_err(|_| OciError::InvalidJson)
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, OciError> {
        let mut val = 0u16;
        for _ in 0..4 {
            let b = self.peek().ok_or(OciError::InvalidJson)?;
            self.pos += 1;
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err(OciError::InvalidJson),
            };
            val = (val << 4) | digit;
        }
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<String, OciError> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.peek().ok_or(OciError::InvalidJson)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0C'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            let ch = char::from_u32(code as u32).ok_or(OciError::InvalidJson)?;
                            out.push(ch);
                        }
                        _ => return Err(OciError::InvalidJson),
                    }
                }
                c if c < 0x20 => return Err(OciError::InvalidJson),
                c if c < 0x80 => out.push(c as char),
                _ => {
                    let start = self.pos - 1;
                    let remaining = &self.src[start..];
                    let len = utf8_char_len(remaining[0]).ok_or(OciError::InvalidJson)?;
                    if remaining.len() < len {
                        return Err(OciError::InvalidJson);
                    }
                    let s = core::str::from_utf8(&remaining[..len])
                        .map_err(|_| OciError::InvalidJson)?;
                    let ch = s.chars().next().ok_or(OciError::InvalidJson)?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        Err(OciError::InvalidJson)
    }

    fn parse_array(&mut self) -> Result<JsonValue, OciError> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(OciError::InvalidJson);
        }
        self.depth += 1;
        self.expect_byte(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(OciError::InvalidJson),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, OciError> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(OciError::InvalidJson);
        }
        self.depth += 1;
        self.expect_byte(b'{')?;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err(OciError::InvalidJson),
            }
        }
    }
}

fn utf8_char_len(lead: u8) -> Option<usize> {
    if lead < 0x80 {
        Some(1)
    } else if (0xC2..=0xDF).contains(&lead) {
        Some(2)
    } else if (0xE0..=0xEF).contains(&lead) {
        Some(3)
    } else if (0xF0..=0xF4).contains(&lead) {
        Some(4)
    } else {
        None
    }
}

fn parse_string_array(val: &JsonValue) -> Result<Vec<String>, OciError> {
    let arr = val.as_array().ok_or(OciError::InvalidSpec)?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(String::from(item.as_str().ok_or(OciError::InvalidSpec)?));
    }
    Ok(out)
}

/// Parses an OCI Runtime Spec v1.1 `config.json` document into [`OciContainerSpec`].
///
/// Accepts both nested OCI v1.1 sections (`process`, `root`, `linux.resources`,
/// `linux.namespaces`, `linux.seccomp`) and flat field aliases (`container_id`,
/// `args`, `env`, `readonly_rootfs`, `memory_limit_bytes`, `cpu_quota_us`,
/// `pid_limit`, `namespaces`, `allowed_syscalls`).
#[allow(dead_code)]
pub fn parse_oci_config_json(input: &str) -> Result<OciContainerSpec, OciError> {
    let mut parser = JsonParser::new(input);
    let root = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.src.len() {
        return Err(OciError::InvalidJson);
    }
    if !matches!(root, JsonValue::Object(_)) {
        return Err(OciError::InvalidJson);
    }

    let oci_version = root
        .get("ociVersion")
        .or_else(|| root.get("oci_version"))
        .and_then(JsonValue::as_str)
        .ok_or(OciError::InvalidSpec)?;

    let container_id = root
        .get("container_id")
        .or_else(|| root.get("id"))
        .and_then(JsonValue::as_str)
        .ok_or(OciError::InvalidSpec)?;

    let hostname = root
        .get("hostname")
        .and_then(JsonValue::as_str)
        .unwrap_or(container_id);

    let process = root.get("process");
    let args = match process
        .and_then(|p| p.get("args"))
        .or_else(|| root.get("args"))
    {
        Some(v) => parse_string_array(v)?,
        None => return Err(OciError::InvalidSpec),
    };

    let env = match process
        .and_then(|p| p.get("env"))
        .or_else(|| root.get("env"))
    {
        Some(v) => parse_string_array(v)?,
        None => Vec::new(),
    };

    let readonly_rootfs = root
        .get("root")
        .and_then(|r| r.get("readonly"))
        .or_else(|| root.get("readonly_rootfs"))
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);

    let linux = root.get("linux");
    let resources = linux.and_then(|l| l.get("resources"));

    let memory_limit_bytes = resources
        .and_then(|r| r.get("memory"))
        .and_then(|m| m.get("limit"))
        .or_else(|| root.get("memory_limit_bytes"))
        .and_then(JsonValue::as_u64)
        .ok_or(OciError::InvalidSpec)?;

    let cpu_quota_us = resources
        .and_then(|r| r.get("cpu"))
        .and_then(|c| c.get("quota"))
        .or_else(|| root.get("cpu_quota_us"))
        .and_then(JsonValue::as_u64)
        .ok_or(OciError::InvalidSpec)?;

    let pid_limit_u64 = resources
        .and_then(|r| r.get("pids"))
        .and_then(|p| p.get("limit"))
        .or_else(|| root.get("pid_limit"))
        .and_then(JsonValue::as_u64)
        .ok_or(OciError::InvalidSpec)?;
    let pid_limit = u32::try_from(pid_limit_u64).map_err(|_| OciError::InvalidSpec)?;

    let mut namespaces = Vec::new();
    if let Some(ns_val) = linux
        .and_then(|l| l.get("namespaces"))
        .or_else(|| root.get("namespaces"))
    {
        let arr = ns_val.as_array().ok_or(OciError::InvalidSpec)?;
        for item in arr {
            let name = match item {
                JsonValue::Str(s) => s.as_str(),
                JsonValue::Object(_) => item
                    .get("type")
                    .and_then(JsonValue::as_str)
                    .ok_or(OciError::InvalidSpec)?,
                _ => return Err(OciError::InvalidSpec),
            };
            namespaces.push(OciNamespace::from_oci_str(name)?);
        }
    }

    let mut allowed_syscalls = Vec::new();
    if let Some(flat_sc) = root.get("allowed_syscalls") {
        allowed_syscalls = parse_string_array(flat_sc)?;
    } else if let Some(sc_rules) = linux
        .and_then(|l| l.get("seccomp"))
        .and_then(|s| s.get("syscalls"))
        .and_then(JsonValue::as_array)
    {
        for rule in sc_rules {
            let action = rule
                .get("action")
                .and_then(JsonValue::as_str)
                .unwrap_or("SCMP_ACT_ALLOW");
            if action == "SCMP_ACT_ALLOW" {
                if let Some(names) = rule.get("names") {
                    allowed_syscalls.extend(parse_string_array(names)?);
                }
            }
        }
    }

    let spec = OciContainerSpec {
        oci_version: String::from(oci_version),
        container_id: String::from(container_id),
        hostname: String::from(hostname),
        args,
        env,
        readonly_rootfs,
        memory_limit_bytes,
        cpu_quota_us,
        pid_limit,
        namespaces,
        allowed_syscalls,
    };
    spec.validate()?;
    Ok(spec)
}

/// Verifies OCI v1.1 parsing, overlayfs copy-up/whiteouts, readonly enforcement, and lifecycle rules.
#[allow(dead_code)]
pub fn oci_runtime_selftest() -> bool {
    // 1. Build base lower layer and overlay delta lower layer with `.wh.` and `.wh..wh..opq`.
    let base_tar = match build_ustar_archive(&[
        TarInput::directory("etc"),
        TarInput::file("etc/hostname", b"base-host"),
        TarInput::file("etc/drop.conf", b"obsolete"),
        TarInput::directory("etc/dropdir"),
        TarInput::file("etc/dropdir/old.txt", b"old"),
        TarInput::executable("bin/init", b"ELF-INIT"),
    ]) {
        Ok(t) => t,
        Err(_) => return false,
    };
    let delta_tar = match build_ustar_archive(&[
        TarInput::file("etc/.wh.drop.conf", &[]),
        TarInput::file("etc/dropdir/.wh..wh..opq", &[]),
        TarInput::file("etc/dropdir/new.txt", b"fresh"),
    ]) {
        Ok(t) => t,
        Err(_) => return false,
    };

    // 2. Reject tar path traversal.
    if let Ok(bad_tar) = build_ustar_archive(&[TarInput::file("../escape", b"bad")]) {
        let mut probe = OverlayRootfs::new(false);
        if probe.add_lower_tar(&bad_tar) != Err(OciError::UnsafeTarPath) {
            return false;
        }
    } else {
        return false;
    }

    // 3. Parse standard OCI v1.1 config.json (writable rootfs).
    let cfg_rw = r#"{
        "ociVersion": "1.1.0",
        "container_id": "wmos-ctr-01",
        "hostname": "sandbox01",
        "process": {
            "args": ["/bin/init", "--serve"],
            "env": ["PATH=/bin", "MODE=prod"]
        },
        "root": { "readonly": false },
        "linux": {
            "resources": {
                "memory": { "limit": 65536 },
                "cpu": { "quota": 50000 },
                "pids": { "limit": 4 }
            },
            "namespaces": [
                { "type": "pid" },
                { "type": "network" },
                { "type": "mount" },
                { "type": "uts" }
            ],
            "seccomp": {
                "syscalls": [
                    { "names": ["read", "write", "exit_group"], "action": "SCMP_ACT_ALLOW" },
                    { "names": ["ptrace"], "action": "SCMP_ACT_ERRNO" }
                ]
            }
        }
    }"#;

    let mut ctr = match OciContainer::from_json(cfg_rw, &[&base_tar, &delta_tar]) {
        Ok(c) => c,
        Err(_) => return false,
    };
    if ctr.state() != ContainerState::Created
        || ctr.spec().oci_version != "1.1.0"
        || ctr.spec().container_id != "wmos-ctr-01"
        || ctr.spec().hostname != "sandbox01"
        || ctr.spec().args.len() != 2
        || ctr.spec().env.len() != 2
        || ctr.spec().readonly_rootfs
        || ctr.spec().memory_limit_bytes != 65536
        || ctr.spec().cpu_quota_us != 50000
        || ctr.spec().pid_limit != 4
        || ctr.spec().namespaces.len() != 4
    {
        return false;
    }

    // 4. Reject invalid JSON / unknown namespace.
    if parse_oci_config_json("{broken").is_ok() {
        return false;
    }
    let bad_ns = r#"{
        "ociVersion": "1.1.0",
        "container_id": "badns",
        "args": ["/bin/sh"],
        "memory_limit_bytes": 1024,
        "cpu_quota_us": 1000,
        "pid_limit": 2,
        "namespaces": ["bogus"]
    }"#;
    if parse_oci_config_json(bad_ns) != Err(OciError::InvalidNamespace) {
        return false;
    }

    // 5. Verify lower whiteouts and opaque directory masking.
    if ctr.read_file("/etc/drop.conf") != Err(OciError::NotFound) {
        return false;
    }
    if ctr.read_file("/etc/dropdir/old.txt") != Err(OciError::NotFound) {
        return false;
    }
    if ctr.read_file("/etc/dropdir/new.txt") != Ok(b"fresh".as_slice()) {
        return false;
    }
    let Ok(etc_entries) = ctr.rootfs().list_dir("/etc") else {
        return false;
    };
    if etc_entries.iter().any(|n| n.starts_with(WHITEOUT_PREFIX)) {
        return false;
    }
    if !etc_entries.iter().any(|n| n == "hostname") || etc_entries.iter().any(|n| n == "drop.conf")
    {
        return false;
    }

    // 6. Verify strict lifecycle transitions: Created -> Running -> Paused -> Running -> Stopped -> Deleted.
    if ctr.pause().is_ok() || ctr.resume().is_ok() || ctr.stop(0).is_ok() || ctr.delete().is_ok() {
        return false;
    }
    if ctr.start().is_err() {
        return false;
    }
    if ctr.state() != ContainerState::Running || ctr.start().is_ok() || ctr.delete().is_ok() {
        return false;
    }
    if ctr.check_syscall("read").is_err() || ctr.check_syscall("ptrace") != Err(OciError::SyscallDenied)
    {
        return false;
    }
    if ctr.spawn_pid() != Ok(2)
        || ctr.spawn_pid() != Ok(3)
        || ctr.spawn_pid() != Ok(4)
        || ctr.spawn_pid() != Err(OciError::PidLimitExceeded)
    {
        return false;
    }

    // 7. Copy-up isolation: upper writes and whiteout deletes never mutate lower layers.
    if ctr.write_file("/etc/hostname", b"upper-host").is_err() {
        return false;
    }
    if ctr.read_file("/etc/hostname") != Ok(b"upper-host".as_slice()) {
        return false;
    }
    if ctr.rootfs().lower_read_file("/etc/hostname") != Some(b"base-host".as_slice()) {
        return false;
    }
    if !ctr.rootfs().is_upper_modified("/etc/hostname") {
        return false;
    }
    if ctr.rootfs.write_at("/bin/init", 4, b"PATCH").is_err() {
        return false;
    }
    if ctr.read_file("/bin/init") != Ok(b"ELF-PATCH".as_slice())
        || ctr.rootfs().lower_read_file("/bin/init") != Some(b"ELF-INIT".as_slice())
    {
        return false;
    }
    if ctr.remove_file("/etc/hostname").is_err() {
        return false;
    }
    if ctr.read_file("/etc/hostname") != Err(OciError::NotFound)
        || ctr.rootfs().lower_read_file("/etc/hostname") != Some(b"base-host".as_slice())
        || ctr.rootfs().upper_whiteout_count() != 1
    {
        return false;
    }
    if ctr.allocate_memory(70000) != Err(OciError::MemoryLimitExceeded) {
        return false;
    }

    // Complete pause -> resume -> stop -> delete cycle.
    if ctr.pause().is_err() || ctr.state() != ContainerState::Paused || ctr.delete().is_ok() {
        return false;
    }
    if ctr.resume().is_err() || ctr.state() != ContainerState::Running {
        return false;
    }
    if ctr.stop(0).is_err() || ctr.state() != ContainerState::Stopped || ctr.exit_code() != Some(0)
    {
        return false;
    }
    if ctr.start().is_ok() || ctr.pause().is_ok() {
        return false;
    }
    if ctr.delete().is_err() || ctr.state() != ContainerState::Deleted {
        return false;
    }
    if ctr.read_file("/bin/init") != Err(OciError::ContainerDeleted) {
        return false;
    }

    // 8. Verify readonly rootfs write/remove denial returns EACCES.
    let cfg_ro = r#"{
        "ociVersion": "1.1.0",
        "container_id": "wmos-ro-01",
        "args": ["/bin/init"],
        "root": { "readonly": true },
        "memory_limit_bytes": 16384,
        "cpu_quota_us": 20000,
        "pid_limit": 2,
        "namespaces": ["pid", "mount"],
        "allowed_syscalls": ["read"]
    }"#;
    let mut ro_ctr = match OciContainer::from_json(cfg_ro, &[&base_tar]) {
        Ok(c) => c,
        Err(_) => return false,
    };
    if ro_ctr.start().is_err() {
        return false;
    }
    match ro_ctr.write_file("/etc/hostname", b"denied") {
        Err(err) if err == OciError::ReadOnlyRootfs && err.errno() == EACCES => {}
        _ => return false,
    }
    match ro_ctr.remove_file("/etc/hostname") {
        Err(err) if err == OciError::ReadOnlyRootfs && err.errno() == EACCES => {}
        _ => return false,
    }
    ro_ctr.read_file("/etc/hostname") == Ok(b"base-host".as_slice())
}
