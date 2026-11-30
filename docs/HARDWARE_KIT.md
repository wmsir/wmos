# WMOS Geek Hardware Kit & Lab Setup Guide (`v6.0.0`)

本文档对应 **Direction 4（极客硬件实验套件）**，指导开发者、高校实验室与创客将 **WMOS (`v6.0.0`)** 从纯虚拟化环境扩展到真实的 **x86_64 迷你主机 + ESP32-S3 + 传感器与继电器** 物理硬件联调平台。

---

## 1. 硬件实验套件 BOM 清单

| 编号 | 物料名称 | 推荐规格型号 | 数量 | 在 WMOS 实验中的角色 |
| :--- | :--- | :--- | :--- | :--- |
| `BOM-01` | x86_64 主控主机 | Intel N100 / J4125 迷你主机（带 UEFI、AHCI SATA/NVMe、Intel e1000/I211 兼容或 USB 网卡，也可先用开发机 QEMU/VMware 替代） | 1 台 | 运行 WMOS 64 位内核、桌面 GUI、Shell 与 Ring-3 程序 |
| `BOM-02` | USB 转 TTL 串口模块 | CP2102 或 CH340G（3.3V TTL 电平，带 TXD/RXD/GND 引脚） | 1 个 | 将宿主机 USB / COM2 (`0x2F8`) 透传至 ESP32-S3 串口 |
| `BOM-03` | 物联网微控制器开发板 | ESP32-S3 DevKitC-1（支持 Wi-Fi 2.4GHz + 双核 + 硬件 UART） | 1 块 | 运行 `firmware/esp32_wmos_node/esp32_wmos_node.ino`，承接 UART 与 Wi-Fi 控制 |
| `BOM-04` | 温湿度传感器 | DHT22 (AM2302) 模块（3.3V-5V，带 10k 上拉电阻） | 1 个 | 为 WMOS `mcu temp` 命令提供真实环境温度读数 |
| `BOM-05` | 继电器执行模块 | 5V 单路光耦隔离继电器（高电平触发，带常开/常闭端子） | 1 个 | 响应 WMOS `iot toggle plug`（UDP `18888`）或 `mcu LED=ON` 控制强电/台灯负载 |
| `BOM-06` | OLED 状态显示屏 | 0.96 英寸 SSD1306 I2C OLED（128x64，3.3V 供电） | 1 块 | 本地实时显示 Wi-Fi IP、温度、Lamp/Plug/AC 开关状态 |
| `BOM-07` | 杜邦线与面包板 | 40 针母对母 / 公对母杜邦线 + 400 孔面包板 + Type-C 数据线 | 1 套 | 免焊接快速搭接实验电路 |

---

## 2. 硬件接线图（COM2 / USB-TTL 与 ESP32-S3）

WMOS 通过 **COM1 (`0x3F8`)** 输出内核启动日志，通过 **COM2 (`0x2F8`, `115200 8N1`)** 与外部 MCU 交换行命令；在无物理 RS232/COM2 接口的迷你主机或 QEMU 环境中，通过 CP2102 USB-TTL 将虚拟 COM2 桥接到 ESP32-S3 的 `Serial1`（`GPIO17=TX`, `GPIO18=RX`）。

```text
+----------------------------------+         +------------------------------+
|  x86_64 Host / QEMU WMOS         |         |  CP2102 USB-TTL (3.3V Logic) |
|  - COM1 (0x3F8): Kernel Debug    |  USB    |  TXD ----------------+       |
|  - COM2 (0x2F8): 115200 8N1      +-------->+  RXD <----------+    |       |
|  - e1000 NIC   : HTTP/MQTT/UDP   |         |  GND --------+  |    |       |
+----------------------------------+         +--------------|--|----|-------+
                                                            |  |    |
      +-----------------------------------------------------+  |    |
      |   +----------------------------------------------------+    |
      |   |   +-----------------------------------------------------+
      v   v   v
+---------------------------------------------------------------------------+
|                        ESP32-S3 DevKitC-1 (3.3V)                          |
|  GND      GPIO17 (UART1_TX)   GPIO18 (UART1_RX)   3V3    5V               |
|  GPIO2 (Status LED)   GPIO4 (Relay IN)   GPIO5 (DHT22 DATA)               |
|  GPIO8 (I2C SDA)      GPIO9 (I2C SCL)                                     |
+----+-----------+-----------+------------+-------------+-------------------+
     |           |           |            |             |
     v           v           v            v             v
 [LED + 220R] [5V Relay]  [DHT22]     [SSD1306 OLED] [USB Power]
              (VCC=5V,    (VCC=3.3V,  (VCC=3.3V,
               GND=GND)    GND=GND)    GND=GND, SDA=8, SCL=9)
```

> **重要电气警告**：CP2102 必须设置为 **3.3V TTL 电平**；严禁将 5V TX 直接接入 ESP32-S3 的 `GPIO18` 引脚。

---

## 3. Arduino IDE 烧录 `esp32_wmos_node.ino` 步骤

1. **安装 ESP32 开发板支持**：
   - 打开 Arduino IDE 2.x，进入 **File -> Preferences**，在 Additional Boards Manager URLs 中填入乐鑫官方板卡索引 URL 并通过 **Boards Manager** 安装 `esp32`（Espressif Systems）。
2. **打开固件工程**：
   - 打开仓库中的 [firmware/esp32_wmos_node/esp32_wmos_node.ino](../firmware/esp32_wmos_node/esp32_wmos_node.ino)。
   - 根据实验室路由器修改 `WIFI_SSID`、`WIFI_PASS` 与 `MQTT_BROKER_IP`。
   - 若已接入 DHT22 并安装了 `DHT sensor library`，将 `#define USE_DHT22 0` 改为 `1`；默认保持 `0` 即可零依赖直接编译。
3. **选择开发板与端口**：
   - **Board**：选择 `ESP32S3 Dev Module`（若使用经典 ESP32 请改为对应型号并调整 `UART1_RX_PIN`/`UART1_TX_PIN`）。
   - **Port**：选择 ESP32-S3 的 USB 串口。
4. **编译并上传**：
   - 点击 **Verify** 确认 0 错误后点击 **Upload** 烧录固件。
5. **串口验证**：
   - 打开 Serial Monitor（波特率 `115200`，行尾选 `Newline`），输入 `temp` 应返回 `TEMP=24C LED=OFF`；输入 `LED=ON` 应返回 `TEMP=24C LED=ON` 并点亮板载/外接 LED。

---

## 4. 在 QEMU / 实机上与 WMOS 联调

### 4.1 宿主机 QEMU 透传物理串口（Linux 示例）

```bash
# 假设 CP2102 识别为 /dev/ttyUSB0（若直接连 ESP32 USB-UART 也可为 /dev/ttyACM0）
stty -F /dev/ttyUSB0 115200 cs8 -cstopb -parenb raw
qemu-system-x86_64 -M q35 -m 256M \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
  -cdrom dist/wmos.iso -drive file=dist/wmos.img,format=raw \
  -netdev user,id=net0 -device e1000,netdev=net0 \
  -serial stdio -serial /dev/ttyUSB0
```

### 4.2 WMOS 终端联调命令

```text
wmos> mcu temp
wmos> mcu LED=ON
wmos> mcu STATUS
wmos> iot set lamp <ESP32_IP> 18080
wmos> iot toggle lamp
wmos> iot set plug <ESP32_IP> 18888
wmos> iot toggle plug
wmos> open iot
```

---

## 5. 极客套件 SKU 与定价体系

| SKU 型号 | 套件名称 | 包含内容 | 建议零售价 |
| :--- | :--- | :--- | :--- |
| `WMOS-KIT-LITE` | 极客传感器基础包 | CP2102 + ESP32-S3 DevKit + DHT22 + 5V 继电器 + 0.96" OLED + 杜邦线 + 预装固件手册 | `$39`（约 RMB 279） |
| `WMOS-KIT-PRO` | 极客全栈主机套装 | `WMOS-KIT-LITE` 全部器件 + N100 迷你主机（预刷 `wmos.img` 与双串口转接线）+ 纸质版 10 章实战指南 | `$199`（约 RMB 1,399） |
| `WMOS-KIT-EDU10` | 高校实验室 10 人班组包 | 10 套 `WMOS-KIT-LITE` + 1 台教学演示网关（内置 OTA / Fleet / Modbus/TCP 实验服务）+ 配套实验指导书授权 | `$349`（约 RMB 2,499） |
