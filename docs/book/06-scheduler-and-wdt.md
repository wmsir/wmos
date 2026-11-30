# 第 6 章：汇编上下文切换、任务优先级与看门狗自愈

## 1. 学习目标

本章剖析 WMOS 的多任务心脏：理解协作式调度与抢占式调度的取舍、用 `global_asm!` 编写 System V AMD64 上下文切换汇编函数、引入 `TaskPriority` 分级，并通过 `wdt_kick` 与 `WdtStats` 为无人值守工业终端构建看门狗自愈机制。

---

## 2. 架构原理：低功耗调度循环与看门狗心跳

1. **System V AMD64 寄存器保存契约**：
   - 在 x86_64 函数调用约定下，`rbx`、`rbp`、`r12`、`r13`、`r14`、`r15` 属于被调用者保存（Callee-Saved）寄存器；
   - 协作式切换函数 `switch_context(old_rsp, new_rsp)` 只需将这 6 个寄存器压入当前任务栈、交换 `rsp` 再依次弹出并执行 `ret`，即可无缝恢复另一任务的执行点。
2. **低功耗 `sti_and_hlt()` 与看门狗**：
   - 主事件循环在无键盘/鼠标/网络待处理任务时执行 `sti_and_hlt()` 使 CPU 休眠等待下次硬件中断，避免 100% 空转烧热芯片；
   - 每次主循环周期性调用 `task::wdt_kick()` 刷新心跳时间戳，监控者或外部硬件可通过 `wdt_stats()` 判断系统是否陷入死循环。

---

## 3. 核心源码导读

### 3.1 调度器与汇编切换（`kernel/src/task/mod.rs`）

[kernel/src/task/mod.rs](../../kernel/src/task/mod.rs) 维护 3 个 `TASK_STACK_SIZE = 16 * 1024` 栈内核任务，并在 `v6.0.0` 中引入 `TaskPriority`：

| 任务 ID | 任务名称 | `TaskPriority` | `ps` 显示标签 | 职责说明 |
| :--- | :--- | :--- | :--- | :--- |
| `0` | `desktop-ui` | `TaskPriority::Critical` | `CRIT` | 主事件循环、图形刷新与输入响应 |
| `1` | `sys-monitor` | `TaskPriority::Normal` | `NORM` | 系统巡检后台协作任务 |
| `2` | `idle-worker` | `TaskPriority::Idle` | `IDLE` | 空闲填充与调度轮转占位任务 |

`switch_context` 与 `task_trampoline` 通过 `global_asm!` 实现：

```asm
switch_context:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rdi], rsp
    mov rsp, rsi
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
```

`spawn_task` 在新任务堆栈顶预埋 `task_trampoline` 返回地址以及 `r12 = entry`，首次被 `switch_context` 弹出时自动跳入 `call r12` 启动任务循环。

### 3.2 看门狗心跳统计（`wdt_kick` 与 `wdt_stats`）

- `wdt_kick()` 在 [kernel/src/main.rs](../../kernel/src/main.rs) 主事件循环的 UI 定时刷新分支（`now.wrapping_sub(last_ui_tick) >= 20`）中持续调用，递增原子计数 `kicks` 并记录当前 PIT 滴答 `last_tick`；
- `wdt_stats() -> WdtStats` 返回 `{ kicks, last_tick, healthy }`，其中 `healthy` 判定条件为 `kicks > 0 && pit::ticks().wrapping_sub(last_tick) < 500`（即 100 Hz PIT 下约 5 秒内有活跃心跳）；
- 当某任务死锁超过 500 ticks 时，`wdt` 命令与 Kiosk 底部状态栏会立即把状态由 `HEALTHY` / `OK` 切换为 `STALE` / `WARN`。

---

## 4. 动手实验（任务巡检与看门狗观测）

在 `WMOS Terminal` 中输入以下命令观察任务切换次数、优先级标签与看门狗健康状态：

```text
wmos> ps
wmos> wdt
wmos> uptime
wmos> ps
```

对比两次 `ps` 输出中的 `switches` 计数器增量以及 `CRIT` / `NORM` / `IDLE` 优先级列，并确认 `wdt` 输出 `Watchdog: HEALTHY`。在 `System Info` 窗口中也可实时看到 `WDT` 计数与当前健康状态。

---

## 5. 自测思考题

1. 为什么协作式调度函数 `switch_context` 不需要显式保存 `rax`、`rcx`、`rdx` 等调用者保存（Caller-Saved）寄存器？
2. `spawn_task` 为什么将 `entry` 函数地址放入 `r12` 槽位而不是直接当作返回地址？
3. 在 `wdt_stats()` 中使用 `pit::ticks().wrapping_sub(last_tick) < 500` 而非直接相减有什么工程意义？
