# 第 7 章：Intel e1000 DMA、DHCP/TCP/HTTP/MQTT 与 Modbus/TCP

## 1. 学习目标

本章带你从零实现完整的工业与物联网网络协议栈：驱动 Intel e1000 网卡收发以太网帧，构建 ARP、DHCPv4、ICMP、UDP、同步 TCP 状态机，并在此基础上跑通 HTTP/1.0、MQTT 3.1.1 以及工业自动化标准的 **Modbus/TCP** 协议。

---

## 2. 架构原理：DMA 环形队列与工业协议分层

```text
[应用/设备层]  http_get / http_get_body / mqtt_publish / modbus_read_holding / modbus_write_single
      |
[传输层]       TcpStream (SYN -> SYN+ACK -> PSH+ACK -> FIN+ACK)   |   UDP (DHCP 68->67 / 40000..49999)
      |
[网络与链路层] IPv4 + ARP 缓存 (16 槽) + ICMP Echo (0x574D)
      |
[驱动硬件层]   Intel e1000 NIC (E1000_MMIO_VIRT = 0xFFFF_B001_0000_0000, 16 槽 RX/TX DMA 环)
```

---

## 3. 核心源码导读

### 3.1 Intel e1000/e1000e 网卡 DMA 驱动（`kernel/src/drivers/e1000.rs`）

[kernel/src/drivers/e1000.rs](../../kernel/src/drivers/e1000.rs) 匹配 PCI 设备 `0x8086`（`0x100E | 0x10D3 | 0x100F | 0x1004`）：
- 将 32 页（`128 KiB`）BAR0 MMIO 空间映射至 `E1000_MMIO_VIRT = 0xFFFF_B001_0000_0000`；
- 写 `REG_IMC (0x00D8) = 0xFFFF_FFFF` 屏蔽中断，置位 `REG_CTRL` `SLU`，清零多播表 `REG_MTA_BASE (0x5200)`；
- 从 PMM 分配 18 个物理页帧构成 `RING_LEN = 16` 的 `RxDesc` / `TxDesc` 环与 `2048 B` 报文缓冲区；
- 读取 `REG_RAL0`/`REG_RAH0`（必要时回退 `REG_EERD` EEPROM）得到 MAC 地址，提供非阻塞 `send_frame` 与 `poll_recv`。

### 3.2 IPv4、DHCPv4、ICMP 与 UDP（`kernel/src/net/mod.rs`）

[kernel/src/net/mod.rs](../../kernel/src/net/mod.rs) 默认配置静态地址 `10.0.2.15/24`、网关 `10.0.2.2`：
- `dhcp_acquire()` 经 UDP `68 -> 67` 发送 `DHCPDISCOVER`（`DHCP_XID = 0x574D_5635`）-> `DHCPOFFER` -> `DHCPREQUEST` -> `DHCPACK` 自动更新 IP 与网关；
- `ping()` 使用 `ICMP_ECHO_ID = 0x574D` 测量往返 RTT；
- `udp_exchange()` 在 `40000..=49999` 临时端口完成请求-应答交换。

### 3.3 TCP、HTTP、MQTT 3.1.1 与 Modbus/TCP（`kernel/src/net/tcp.rs`）

[kernel/src/net/tcp.rs](../../kernel/src/net/tcp.rs) 基于 `pseudo_header_checksum` 与 `TcpStream` 实现同步停等状态机：
- `http_get_body(ip, port, path)` 支持最大 `MAX_HTTP_BYTES = 128 * 1024` 字节响应体剥离 `\r\n\r\n` HTTP 头（支撑第 10 章 OTA 二进制下载与 Fleet 标牌同步）；
- `mqtt_publish` 封装 `CONNECT` (`0x10`)、`CONNACK` 校验、`PUBLISH QoS 0` (`0x30`) 与 `DISCONNECT` (`0xE0`)；
- **Modbus/TCP**：构造 7 字节 MBAP 头（`tx_id: u16 BE`、`proto: 0`、`len: u16 BE`、`unit: u8`）+ PDU：

| 函数名 | 功能码 | 请求 PDU 载荷 | 返回值与校验逻辑 |
| :--- | :--- | :--- | :--- |
| `modbus_read_holding` | `0x03` | `start_addr (u16 BE) + count (1..=32)` | 校验字节数 `2 * count`，返回 `Vec<u16>` |
| `modbus_write_single` | `0x06` | `reg_addr (u16 BE) + value (u16 BE)` | 校验响应报文原样回显寄存器地址与值 |

---

## 4. 动手实验（网络、MQTT 与 PLC 寄存器读写）

确保 QEMU 使用 `-netdev user,id=net0 -device e1000,netdev=net0` 启动，并在终端运行：

```text
wmos> ifconfig
wmos> dhcp
wmos> ping 10.0.2.2
wmos> http 10.0.2.2 18080 /iot/lamp/on
wmos> mqtt 10.0.2.2 11883 home/lamp on
wmos> modbus read 10.0.2.2 15020 1 0 2
wmos> modbus write 10.0.2.2 15020 1 0 42
```

在 `dist/qemu-uefi.log` 中可观察到 `[wmos] dhcp ok`、`[wmos] http ok`、`[wmos] mqtt ok`、`[wmos] modbus read ok` 与 `[wmos] modbus write ok reg0=42`。

---

## 5. 自测思考题

1. 为什么在 `TcpStream::poll_rx_frame` 收到非 TCP 帧（如 ARP 请求）时，必须转发给 `net::handle_non_tcp_frame` 而不是直接丢弃？
2. `Modbus/TCP` 的 7 字节 MBAP 报头中 `len` 字段包含哪些字节的长度？
3. 为什么 `e1000.rs` 初始化阶段写 `REG_IMC = 0xFFFF_FFFF` 关闭网卡硬件中断，转而在主循环使用 `net::poll()` 轮询？
