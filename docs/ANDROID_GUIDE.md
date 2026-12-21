# WMOS 安卓手机真机安装与启动指南（零 Root 方案）

本文档说明如何在现成的零售安卓手机（Android 8.0–15，无需解锁 Bootloader、无需 Root）上直接安装 **WMOS Launcher APK** 并引导**真实的 WMOS `x86_64` 内核镜像（`wmos.img`）**，开机自动进入 **iOS 18 灵动岛 + SpringBoard 手机形态**。

---

## 一、技术原理与硬件现实（诚实说明）

- **为什么不能把 `wmos.img` 直接裸刷到安卓手机替换原系统？**
  零售安卓手机普遍采用 **ARM64 (`aarch64`)** 处理器、锁定 Bootloader 且屏幕/触控/GPU/基带强绑定厂商闭源驱动，物理上不支持直接刷入 `x86_64` 裸机内核。
- **WMOS 零 Root 移动方案如何工作？**
  WMOS 通过 **WMOS Launcher APK + Termux + QEMU `x86_64` + UEFI OVMF (`bochs-display 640×960`)** 在手机端引导**完全真实的 `wmos.img` 内核与全部应用**（原生 MP3 音乐、FFmpeg 影音、TinyCC C99 编译器、Chrome + QuickJS、企鹅聊 QQ）。
  内核启动后检测到竖屏分辨率（`640×960`，`height > width`），自动识别 `form_factor=phone` 并直接进入 **iOS 18 灵动岛 + SpringBoard 触控界面**。

---

## 二、3 步上手安装（5 分钟完成）

### 第 1 步：安装 3 个基础应用
1. 从 GitHub Release 下载并安装 **`WMOS-Launcher.apk`**（或从 `android/wmos-launcher/` 自行构建）。
2. 从 F-Droid 安装 **[Termux](https://f-droid.org/packages/com.termux/)**（请勿使用过期的 Play Store 旧版）。
3. 安装任意 VNC 客户端（推荐开源免费的 **[AVNC](https://f-droid.org/packages/com.gaurav.avnc/)**）或 **Termux:X11**。

### 第 2 步：在 Termux 中完成一次初始化
打开 `WMOS Launcher` 点击 **「复制一键初始化命令」**，粘贴到 Termux 中回车即可（或直接运行）：

```bash
pkg update -y && pkg install -y curl qemu-system-x86-64-headless qemu-utils edk2-ovmf pulseaudio
mkdir -p ~/.wmos
curl -fsSL https://raw.githubusercontent.com/wmsir/wmos/main/tools/android/wmos_android_launcher.sh -o ~/.wmos/wmos_android_launcher.sh
chmod +x ~/.wmos/wmos_android_launcher.sh
bash ~/.wmos/wmos_android_launcher.sh --download --profile phone
```

> **提示**：如希望从 `WMOS Launcher` App 一键直接拉起 Termux，请在 Termux 中执行一次：
> ```bash
> echo "allow-external-apps=true" >> ~/.termux/termux.properties
> ```

### 第 3 步：连接画面进入 WMOS iOS 18
- 启动后打开 **AVNC**（或在 `WMOS Launcher` 中点击 **「打开 VNC / Termux:X11 画面」**），连接地址 **`127.0.0.1:5901`**；
- 数秒后即可看到 **WMOS v62.0.0 iOS 18 竖屏主屏幕**（`WMOS-Launcher.apk v62.0.0` / `versionCode=6200` 内置本机硬件兼容度、AVF/pKVM 就绪度检测卡片及 `Native ARM64 AVF` / `x86_64 iOS 18` 架构切换器）：
  - 点击顶部 **灵动岛（Dynamic Island）** 可展开/收起实时音乐播控卡片；
  - 点击右上角状态栏可下拉 **控制中心**（随时切换 `Mac / iPad / iPhone` 形态与调节系统音量）；
  - 点击底部 **Home 指示条** 或应用内 `< 主屏幕` 即可返回桌面，点击 `多任务` 打开卡片切换器。

---

## 三、启动参数速查（`tools/android/wmos_android_launcher.sh`）

| 参数 | 说明 | 示例 |
| :--- | :--- | :--- |
| `--profile <phone\|tablet\|desktop>` | 屏幕分辨率与形态预设（默认 `phone` `640×960`） | `--profile phone` / `--profile tablet` |
| `--display <vnc\|x11>` | 显示桥接方式（默认 `vnc` `:5901`） | `--display x11` |
| `--img <path>` | 指定本地 `wmos.img` 路径 | `--img /sdcard/Download/WMOS/wmos.img` |
| `--ram <MB>` / `--cpus <N>` | 分配给 WMOS 内核的内存与 SMP 核数 | `--ram 1024 --cpus 4` |
| `--reset-disk` | 用原始镜像重置 `~/.wmos/wmos-persist.img` | `--reset-disk` |
