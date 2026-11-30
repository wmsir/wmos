# 第 9 章：COM2 MCU 驱动、IoT 总线与 ESP32-S3 实机联调

## 1. 学习目标

本章把操作系统带出纯软件世界：学习 WMOS 如何通过 `COM2 (0x2F8)` 串口与 Wi-Fi 四协议控制总线统一管理异构智能设备，并烧录运行 [esp32_wmos_node.ino](../../firmware/esp32_wmos_node/esp32_wmos_node.ino) 固件实现真实硬件联动。

---

## 2. 架构原理：异构物联网统一控制总线

[kernel/src/iot/mod.rs](../../kernel/src/iot/mod.rs) 将不同物理层与传输协议抽象为统一的 `DeviceKind` 枚举与 `SmartDevice` 描述符：

| 设备 ID | 显示名称 | `DeviceKind` 传输协议 | 默认端点 / 端口 | 交互协议细节 |
| :--- | :--- | :--- | :--- | :--- |
| `lamp` | `Desk Lamp (HTTP)` | `WifiHttp` | `10.0.2.2:18080` | `HTTP/1.0 GET /iot/lamp/on` 或 `/off` |
| `ac` | `Living AC (MQTT)` | `WifiMqtt` | `10.0.2.2:11883` | MQTT 3.1.1 QoS-0 `PUBLISH home/ac/power` |
| `plug` | `Smart Plug (UDP)` | `WifiUdp` | `10.0.2.2:18888` | UDP 请求 `"ON"` / `"OFF"` 并接收回执 |
| `mcu` | `ESP32 MCU (COM2)` | `UartMcu` | `0x2F8` (`115200 8N1`) | 行命令 `LED=ON` / `LED=OFF` / `temp` |

---

## 3. 核心源码导读

### 3.1 COM2 外设串口驱动（`kernel/src/arch/serial.rs`）

`com2_init()` 将 `COM2 (0x2F8)` 初始化为 `115200 8N1` 与 14 字节 FIFO。核心函数 `com2_exchange_line(cmd, timeout_ticks)` 的工作流如下：
1. 读取 `LSR_RX_READY (0x01)` 排空历史残留字节，避免旧回执错位；
2. 写入指令并自动补齐 `'\n'`；
3. 在 `pit::ticks()` 超时窗口内轮询接收最多 128 字节（遇到 `'\n'` 提前结束），期间调用 `task::yield_now()` 让出调度器并返回整行回复。

### 3.2 IoT 控制总线（`kernel/src/iot/mod.rs`）

- `init()` 种子化 `lamp`、`ac`、`plug`、`mcu` 四台设备，供 `WMOS IoT Hub`（`IotApp`）和终端共享；
- `toggle(id)` 根据 `DeviceKind` 自动路由至 HTTP、MQTT、UDP 或 COM2 UART，并在串口打印 `[wmos] iot toggle <id> ok state=<on|off>`；
- `set_endpoint(id, ip, port)` 支持运行时修改任意设备 IP 与端口以对接局域网真实节点；
- `mcu_send(cmd)` 通过 `com2_exchange_line(cmd, 80)` 与 MCU 对话并记录 `[wmos] mcu ok <reply>`：

```rust
DeviceKind::UartMcu => {
    let cmd = if next_on { "LED=ON" } else { "LED=OFF" };
    serial::com2_exchange_line(cmd, 80).ok_or("COM2 MCU timeout")?
}
```

### 3.3 配套 ESP32-S3 固件（`firmware/esp32_wmos_node/esp32_wmos_node.ino`）

配套固件在单颗 ESP32-S3 上同时运行 4 个服务：
- **双路 UART (`Serial` + `Serial1` @ `115200 8N1`)**：解析 `temp`、`STATUS`、`LED=ON`、`LED=OFF`，输出标准格式 `TEMP=24C LED=ON\n`；
- **HTTP `WebServer` (`18080`)**：响应 `/iot/lamp/on`、`/iot/lamp/off`、`/iot/status`；
- **`WiFiUDP` (`18888`)**：响应 `"ON"`/`"OFF"` 控制继电器；
- **原生 `WiFiClient` MQTT 3.1.1 订阅端 (`11883`)**：自动连接 Broker 并订阅 `home/ac/power` 与 `home/lamp`。

---

## 4. 动手实验（虚拟 Mock 与真实 ESP32-S3 联调）

参照 [docs/HARDWARE_KIT.md](../HARDWARE_KIT.md) 将 ESP32-S3 烧录后通过 CP2102 接入主机，在 WMOS 终端执行：

```text
wmos> mcu temp
wmos> mcu LED=ON
wmos> iot list
wmos> iot toggle plug
wmos> iot set lamp 192.168.1.50 18080
wmos> iot toggle lamp
wmos> open iot
```

在 `WMOS IoT Hub` 图形窗口中点击 `[DHCP]`、`[Toggle]` 与 `[Temp]` 按钮，可同步触发物理 LED 与继电器动作。

---

## 5. 自测思考题

1. `com2_exchange_line` 在发送新指令之前为什么要先循环读取并丢弃 `COM2` RX FIFO 中的残留数据？
2. 为什么 `esp32_wmos_node.ino` 中同时初始化了 USB `Serial` 和硬件 `Serial1`？
3. 在 `iot/mod.rs` 中，如何通过命令动态把 `lamp` 的目标地址从 QEMU 默认 `10.0.2.2` 切换到局域网真实 ESP32 IP？
