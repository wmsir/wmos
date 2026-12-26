package com.wmos.launcher;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.DownloadManager;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.provider.OpenableColumns;
import android.text.InputType;
import android.util.DisplayMetrics;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;

/**
 * WMOS v81.0.0 Zero-Root Android Mobile Launcher & Native Super Device LAN Companion.
 * 1) Live hardware compatibility probe (ABI, API level, Android 13+ ARM64 AVF/pKVM, display DPI).
 * 2) Launches WMOS via 1-tap Native ARM64 AVF or x86_64 iOS 18 (Termux + QEMU + UEFI OVMF).
 * 3) Built-in zero-dependency LAN Super Device Companion (UDP :19996 Discovery & Universal Clipboard,
 *    TCP :19997 WMOS-DROP1 AirDrop binary file transfer directly from Android to PC WMOS).
 */
public class MainActivity extends Activity {

    private static final String WMOS_VERSION = "81.0.0";
    private static final String RELEASE_IMG_URL =
            "https://github.com/wmsir/wmos/releases/latest/download/wmos.img";
    private static final String RELEASE_ARM64_URL =
            "https://github.com/wmsir/wmos/releases/latest/download/wmos-aarch64-avf.tar.gz";
    private static final String SCRIPT_RAW_URL =
            "https://raw.githubusercontent.com/wmsir/wmos/main/tools/android/wmos_android_launcher.sh";
    private static final int REQ_PICK_IMG = 2601;
    private static final int REQ_PICK_DROP_FILE = 3201;
    private static final int SUPERDEV_UDP_PORT = 19996;
    private static final int SUPERDEV_TCP_PORT = 19997;

    private String selectedArch = "x86_64";
    private String selectedProfile = "phone";
    private String selectedDisplay = "vnc";
    private String selectedRam = "512";
    private String selectedCpus = "2";
    private String customImgHint = "";
    private boolean avfReady = false;
    private String recommendedArch = "x86_64";
    private String recommendedProfile = "phone";

    private TextView statusBadge;
    private TextView compatSummary;
    private TextView modeHintLabel;
    private TextView previewCmd;
    private EditText peerIpInput;
    private TextView superdevStatus;
    private TextView[] archBtns = new TextView[2];
    private TextView[] profileBtns = new TextView[3];
    private TextView[] displayBtns = new TextView[2];
    private TextView[] ramBtns = new TextView[2];
    private TextView[] cpuBtns = new TextView[2];

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        ScrollView scroll = new ScrollView(this);
        scroll.setBackgroundColor(Color.parseColor("#0A0E1A"));
        scroll.setFillViewport(true);

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(dp(18), dp(22), dp(18), dp(28));
        scroll.addView(root);

        // Dynamic Island style header pill
        LinearLayout island = new LinearLayout(this);
        island.setOrientation(LinearLayout.HORIZONTAL);
        island.setGravity(Gravity.CENTER);
        island.setBackground(roundRect("#06080E", "#2C3B5E", 24));
        island.setPadding(dp(18), dp(8), dp(18), dp(8));
        LinearLayout.LayoutParams islandLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        islandLp.gravity = Gravity.CENTER_HORIZONTAL;
        islandLp.bottomMargin = dp(16);
        TextView islandTxt = label("WMOS v" + WMOS_VERSION + "  •  ARM64 AVF + x86_64 iOS 18 / 超级终端", 12, "#E2ECFF", true);
        island.addView(islandTxt);
        root.addView(island, islandLp);

        // Title + Subtitle
        TextView title = label("WMOS v" + WMOS_VERSION + " 移动启动器", 24, "#FFFFFF", true);
        title.setGravity(Gravity.CENTER);
        root.addView(title);

        String primaryAbi = Build.SUPPORTED_ABIS.length > 0 ? Build.SUPPORTED_ABIS[0] : "arm64-v8a";
        TextView sub = label("零 Root 真核启动 • " + Build.MODEL + " (" + primaryAbi + ", API " + Build.VERSION.SDK_INT + ")", 13, "#9AB0D4", false);
        sub.setGravity(Gravity.CENTER);
        sub.setPadding(0, dp(4), 0, dp(14));
        root.addView(sub);

        // Compute live device hardware compatibility before building cards
        String compatText = probeDeviceCompatibility();
        selectedArch = recommendedArch;
        selectedProfile = recommendedProfile;

        // Live Environment & Device Hardware Compatibility Card
        LinearLayout envCard = card();
        envCard.addView(label("设备硬件兼容性体检", 14, "#FFFFFF", true));
        statusBadge = label("", 12, "#6EE7B7", true);
        statusBadge.setPadding(0, dp(6), 0, 0);
        envCard.addView(statusBadge);
        compatSummary = label(compatText, 12, "#C7D7F5", false);
        compatSummary.setTypeface(Typeface.MONOSPACE);
        compatSummary.setPadding(0, dp(8), 0, 0);
        envCard.addView(compatSummary);
        TextView note = label(
                "说明：支持 Android 13+ ARM64 AVF/pKVM 原生微内核模式，或通过零 Root Termux + QEMU/UEFI 启动完整 x86_64 wmos.img（竖屏自动进入 iOS 18 灵动岛桌面）。",
                11, "#A8B8D8", false);
        note.setPadding(0, dp(8), 0, 0);
        envCard.addView(note);
        root.addView(envCard);

        // 1. 1-Tap Mode Selector (Native ARM64 AVF vs x86_64 iOS 18) & Profile
        LinearLayout profCard = card();
        profCard.addView(label("1. 一键运行模式与苹果系统形态", 14, "#FFFFFF", true));
        LinearLayout archRow = hRow();
        String[] archNames = {"x86_64 iOS 18\n(Termux + QEMU)", "Native ARM64 AVF\n(pKVM 原生微内核)"};
        String[] archKeys = {"x86_64", "aarch64"};
        for (int i = 0; i < 2; i++) {
            final String key = archKeys[i];
            TextView b = pillButton(archNames[i], key.equals(selectedArch));
            b.setOnClickListener(v -> {
                selectedArch = key;
                if ("x86_64".equals(key)) {
                    selectedProfile = "phone";
                }
                refreshUi();
            });
            archBtns[i] = b;
            archRow.addView(b, weightLp(i == 0 ? 8 : 0));
        }
        profCard.addView(archRow);
        modeHintLabel = label("", 11, "#7DD3FC", false);
        modeHintLabel.setPadding(0, dp(8), 0, 0);
        profCard.addView(modeHintLabel);
        LinearLayout profRow = hRow();
        String[] profNames = {"iPhone\niOS 18", "iPad\niPadOS 18", "Mac\nmacOS"};
        String[] profKeys = {"phone", "tablet", "desktop"};
        for (int i = 0; i < 3; i++) {
            final String key = profKeys[i];
            TextView b = pillButton(profNames[i], i == 0);
            b.setOnClickListener(v -> {
                selectedProfile = key;
                refreshUi();
            });
            profileBtns[i] = b;
            profRow.addView(b, weightLp(i < 2 ? 8 : 0));
        }
        profCard.addView(profRow);
        root.addView(profCard);

        // 2. Display & Hardware Resources
        LinearLayout hwCard = card();
        hwCard.addView(label("2. 显示桥接与虚拟硬件配置", 14, "#FFFFFF", true));

        LinearLayout dispRow = hRow();
        String[] dispNames = {"VNC :5901 (AVNC/RealVNC)", "Termux:X11 (原生直连)"};
        String[] dispKeys = {"vnc", "x11"};
        for (int i = 0; i < 2; i++) {
            final String key = dispKeys[i];
            TextView b = pillButton(dispNames[i], i == 0);
            b.setOnClickListener(v -> {
                selectedDisplay = key;
                refreshUi();
            });
            displayBtns[i] = b;
            dispRow.addView(b, weightLp(i == 0 ? 8 : 0));
        }
        hwCard.addView(dispRow);

        LinearLayout resRow = hRow();
        String[] rams = {"512", "1024"};
        for (int i = 0; i < 2; i++) {
            final String val = rams[i];
            TextView b = pillButton("内存 " + val + "M", i == 0);
            b.setOnClickListener(v -> {
                selectedRam = val;
                refreshUi();
            });
            ramBtns[i] = b;
            resRow.addView(b, weightLp(6));
        }
        String[] cpus = {"2", "4"};
        for (int i = 0; i < 2; i++) {
            final String val = cpus[i];
            TextView b = pillButton(val + " 核 SMP", i == 0);
            b.setOnClickListener(v -> {
                selectedCpus = val;
                refreshUi();
            });
            cpuBtns[i] = b;
            resRow.addView(b, weightLp(i == 0 ? 6 : 0));
        }
        hwCard.addView(resRow);
        root.addView(hwCard);

        // 3. Action Buttons
        root.addView(actionButton("一键启动 WMOS 真核 (调用 Termux)", "#0A84FF", v -> launchInTermux()));
        root.addView(actionButton("下载最新 wmos.img 系统镜像", "#22C55E", v -> downloadWmosImage()));
        root.addView(actionButton("打开 VNC / Termux:X11 画面", "#6366F1", v -> openViewerApp()));

        LinearLayout subBtns = hRow();
        TextView pickBtn = actionButton("选择本地 .img", "#24304A", v -> pickLocalImage());
        TextView copyBtn = actionButton("复制一键初始化命令", "#24304A", v -> copySetupCommand());
        subBtns.addView(pickBtn, weightLp(8));
        subBtns.addView(copyBtn, weightLp(0));
        root.addView(subBtns);

        // 4. Built-in Super Device LAN Companion Card (UDP :19996 + TCP :19997 WMOS-DROP1)
        LinearLayout sdCard = card();
        sdCard.addView(label("4. 超级终端局域网伴侣 (直连电脑端 WMOS)", 14, "#FFFFFF", true));
        TextView sdHint = label("UDP :19996 自动发现与通用剪贴板 • TCP :19997 隔空投送文件", 11, "#9AB0D4", false);
        sdHint.setPadding(0, dp(4), 0, dp(8));
        sdCard.addView(sdHint);

        peerIpInput = new EditText(this);
        peerIpInput.setText("192.168.1.100");
        peerIpInput.setHint("输入电脑 WMOS 局域网 IP (例如 192.168.1.100)");
        peerIpInput.setHintTextColor(Color.parseColor("#64748B"));
        peerIpInput.setTextColor(Color.WHITE);
        peerIpInput.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        peerIpInput.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        peerIpInput.setSingleLine(true);
        peerIpInput.setBackground(roundRect("#0B1120", "#334155", 10));
        peerIpInput.setPadding(dp(12), dp(10), dp(12), dp(10));
        sdCard.addView(peerIpInput);

        LinearLayout sdBtns = hRow();
        TextView discBtn = pillButton("发现 WMOS", true);
        discBtn.setOnClickListener(v -> runSuperdevDiscover());
        TextView clipBtn = pillButton("推剪贴板", false);
        clipBtn.setOnClickListener(v -> runSuperdevPushClip());
        TextView dropBtn = pillButton("隔空投送", false);
        dropBtn.setOnClickListener(v -> pickFileForAirDrop());
        sdBtns.addView(discBtn, weightLp(6));
        sdBtns.addView(clipBtn, weightLp(6));
        sdBtns.addView(dropBtn, weightLp(0));
        sdCard.addView(sdBtns);

        superdevStatus = label("超级终端就绪：请确保手机与 WMOS 处于同一局域网", 11, "#6EE7B7", false);
        superdevStatus.setPadding(0, dp(8), 0, 0);
        sdCard.addView(superdevStatus);
        root.addView(sdCard);

        // Command Preview Card
        LinearLayout cmdCard = card();
        cmdCard.addView(label("Termux 实际执行指令预览", 12, "#9AB0D4", true));
        previewCmd = label("", 11, "#7DD3FC", false);
        previewCmd.setTypeface(Typeface.MONOSPACE);
        previewCmd.setPadding(0, dp(6), 0, 0);
        cmdCard.addView(previewCmd);
        root.addView(cmdCard);

        setContentView(scroll);
        refreshUi();
    }

    private String probeDeviceCompatibility() {
        StringBuilder abiList = new StringBuilder();
        boolean isArm64 = false;
        String[] abis = Build.SUPPORTED_ABIS;
        for (int i = 0; i < abis.length; i++) {
            if (i > 0) abiList.append(", ");
            abiList.append(abis[i]);
            if ("arm64-v8a".equals(abis[i])) {
                isArm64 = true;
            }
        }
        if (abiList.length() == 0) {
            abiList.append("unknown");
        }

        int sdk = Build.VERSION.SDK_INT;
        boolean isAndroid13Plus = sdk >= 33;
        boolean hasAvfFeature = getPackageManager().hasSystemFeature("android.software.virtualization_framework");
        boolean hasKvmNode = new File("/dev/kvm").exists();
        avfReady = isArm64 && isAndroid13Plus && (hasAvfFeature || hasKvmNode);

        DisplayMetrics dm = getResources().getDisplayMetrics();
        int widthPx = dm.widthPixels;
        int heightPx = dm.heightPixels;
        int dpi = dm.densityDpi > 0 ? dm.densityDpi : 160;
        int minPx = Math.min(widthPx, heightPx);
        int maxPx = Math.max(widthPx, heightPx);
        int swDp = (minPx * 160) / dpi;

        if (swDp >= 600) {
            recommendedProfile = "tablet";
        } else if (maxPx >= 1600 && dpi <= 240) {
            recommendedProfile = "desktop";
        } else {
            recommendedProfile = "phone";
        }
        recommendedArch = avfReady ? "aarch64" : "x86_64";

        String avfStatus;
        if (avfReady) {
            avfStatus = "READY (AVF=" + hasAvfFeature + ", /dev/kvm=" + hasKvmNode + ")";
        } else if (isArm64 && isAndroid13Plus) {
            avfStatus = "API 33+ ARM64 (firmware pKVM disabled/hidden)";
        } else {
            avfStatus = "Unavailable (requires Android 13+ & arm64-v8a)";
        }

        String recProfileLabel = "tablet".equals(recommendedProfile)
                ? "iPadOS 18 (960x640)"
                : ("desktop".equals(recommendedProfile) ? "macOS (1280x800)" : "iOS 18 (640x960)");
        String recModeLabel = "aarch64".equals(recommendedArch)
                ? "Native ARM64 AVF"
                : "x86_64 iOS 18";

        return "ABI     : " + abiList + "\n"
                + "Android : " + Build.VERSION.RELEASE + " (API " + sdk + ")\n"
                + "AVF/pKVM: " + avfStatus + "\n"
                + "Display : " + widthPx + "x" + heightPx + " px @ " + dpi + " dpi (sw=" + swDp + "dp)\n"
                + "Auto Rec: " + recModeLabel + " / " + recProfileLabel;
    }

    private void refreshUi() {
        boolean hasTermux = isInstalled("com.termux");
        File dlImg = new File(Environment.getExternalStoragePublicDirectory(
                Environment.DIRECTORY_DOWNLOADS), "WMOS/wmos.img");
        boolean hasImg = dlImg.exists() || !customImgHint.isEmpty();

        String status = "Termux: " + (hasTermux ? "已安装" : "未安装 (请先从 F-Droid 安装)")
                + "  |  wmos.img: " + (hasImg ? "就绪" : "待下载")
                + "  |  AVF: " + (avfReady ? "就绪" : "兼容模式");
        statusBadge.setText(status);
        statusBadge.setTextColor(Color.parseColor(hasTermux || avfReady ? "#6EE7B7" : "#FBBF24"));

        if (modeHintLabel != null) {
            if ("aarch64".equals(selectedArch)) {
                modeHintLabel.setText(avfReady
                        ? "当前模式：Native ARM64 AVF（本机已具备 Android 13+ ARM64 虚拟化能力）"
                        : "当前模式：Native ARM64 AVF（未检测到 pKVM，Termux 将以 qemu-system-aarch64 兼容运行）");
                modeHintLabel.setTextColor(Color.parseColor(avfReady ? "#6EE7B7" : "#FBBF24"));
            } else {
                modeHintLabel.setText("当前模式：x86_64 iOS 18（引导完整 wmos.img，竖屏自动启用灵动岛桌面）");
                modeHintLabel.setTextColor(Color.parseColor("#7DD3FC"));
            }
        }

        String[] archKeys = {"x86_64", "aarch64"};
        for (int i = 0; i < 2; i++) {
            stylePill(archBtns[i], selectedArch.equals(archKeys[i]));
        }
        String[] profKeys = {"phone", "tablet", "desktop"};
        for (int i = 0; i < 3; i++) {
            stylePill(profileBtns[i], selectedProfile.equals(profKeys[i]));
        }
        String[] dispKeys = {"vnc", "x11"};
        for (int i = 0; i < 2; i++) {
            stylePill(displayBtns[i], selectedDisplay.equals(dispKeys[i]));
        }
        String[] rams = {"512", "1024"};
        for (int i = 0; i < 2; i++) {
            stylePill(ramBtns[i], selectedRam.equals(rams[i]));
        }
        String[] cpus = {"2", "4"};
        for (int i = 0; i < 2; i++) {
            stylePill(cpuBtns[i], selectedCpus.equals(cpus[i]));
        }
        previewCmd.setText(buildBootstrapCommand());
    }

    private String buildLaunchFlags() {
        return "--profile " + selectedProfile
                + " --display " + selectedDisplay
                + " --ram " + selectedRam
                + " --cpus " + selectedCpus;
    }

    private String buildBootstrapCommand() {
        if ("aarch64".equals(selectedArch)) {
            return "mkdir -p ~/.wmos && cd ~/.wmos && "
                    + "[ -f wmos-aarch64.elf ] || (curl -fsSL " + RELEASE_ARM64_URL
                    + " -o wmos-aarch64-avf.tar.gz && tar -xzf wmos-aarch64-avf.tar.gz) && "
                    + "qemu-system-aarch64 -M virt -cpu cortex-a72 -m 256M -nographic -kernel wmos-aarch64.elf";
        }
        return "mkdir -p ~/.wmos && "
                + "[ -x ~/.wmos/wmos_android_launcher.sh ] || curl -fsSL "
                + SCRIPT_RAW_URL + " -o ~/.wmos/wmos_android_launcher.sh && "
                + "chmod +x ~/.wmos/wmos_android_launcher.sh && "
                + "bash ~/.wmos/wmos_android_launcher.sh " + buildLaunchFlags();
    }

    private String buildFirstTimeSetupCommand() {
        if ("aarch64".equals(selectedArch)) {
            return "pkg update -y && pkg install -y curl tar qemu-system-aarch64-headless && " + buildBootstrapCommand();
        }
        return "pkg update -y && pkg install -y curl qemu-system-x86-64-headless qemu-utils edk2-ovmf pulseaudio && "
                + "mkdir -p ~/.wmos && curl -fsSL " + SCRIPT_RAW_URL
                + " -o ~/.wmos/wmos_android_launcher.sh && chmod +x ~/.wmos/wmos_android_launcher.sh && "
                + "bash ~/.wmos/wmos_android_launcher.sh --download " + buildLaunchFlags();
    }

    private void launchInTermux() {
        if (!isInstalled("com.termux")) {
            copyToClipboard(buildFirstTimeSetupCommand());
            new AlertDialog.Builder(this)
                    .setTitle("需要先安装 Termux")
                    .setMessage("检测到本机尚未安装 Termux (F-Droid 版本)。\n\n已将一键安装与启动命令复制到剪贴板！安装 Termux 后粘贴运行即可进入 WMOS iOS 18 桌面。")
                    .setPositiveButton("我知道了", null)
                    .show();
            return;
        }
        try {
            Intent intent = new Intent("com.termux.RUN_COMMAND");
            intent.setClassName("com.termux", "com.termux.app.RunCommandService");
            intent.putExtra("com.termux.RUN_COMMAND_PATH", "/data/data/com.termux/files/usr/bin/bash");
            intent.putExtra("com.termux.RUN_COMMAND_ARGUMENTS", new String[]{"-lc", buildBootstrapCommand()});
            intent.putExtra("com.termux.RUN_COMMAND_WORKDIR", "/data/data/com.termux/files/home");
            intent.putExtra("com.termux.RUN_COMMAND_BACKGROUND", false);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                startForegroundService(intent);
            } else {
                startService(intent);
            }
            Toast.makeText(this, "已向 Termux 发送启动指令，随后点击「打开 VNC/X11」查看画面", Toast.LENGTH_LONG).show();
        } catch (Exception ex) {
            copyToClipboard(buildFirstTimeSetupCommand());
            new AlertDialog.Builder(this)
                    .setTitle("请在 Termux 中允许外部调用")
                    .setMessage("已在剪贴板复制完整启动命令。\n\n若需一键拉起，请在 Termux 中执行：\necho 'allow-external-apps=true' >> ~/.termux/termux.properties\n\n或直接在 Termux 粘贴剪贴板命令运行。")
                    .setPositiveButton("打开 Termux", (d, w) -> {
                        Intent launch = getPackageManager().getLaunchIntentForPackage("com.termux");
                        if (launch != null) startActivity(launch);
                    })
                    .setNegativeButton("取消", null)
                    .show();
        }
    }

    private void downloadWmosImage() {
        try {
            boolean isArm64 = "aarch64".equals(selectedArch);
            String url = isArm64 ? RELEASE_ARM64_URL : RELEASE_IMG_URL;
            String fileName = isArm64 ? "wmos-aarch64-avf.tar.gz" : "wmos.img";
            DownloadManager dm = (DownloadManager) getSystemService(Context.DOWNLOAD_SERVICE);
            DownloadManager.Request req = new DownloadManager.Request(Uri.parse(url));
            req.setTitle("WMOS v" + WMOS_VERSION + " 系统镜像 (" + fileName + ")");
            req.setDescription(isArm64 ? "正在下载 WMOS 原生 ARM64 微内核镜像..." : "正在下载真实 WMOS x86_64 磁盘镜像...");
            req.setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED);
            req.setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, "WMOS/" + fileName);
            if (dm != null) {
                dm.enqueue(req);
                Toast.makeText(this, "已开始后台下载到 Download/WMOS/" + fileName, Toast.LENGTH_LONG).show();
            }
        } catch (Exception ex) {
            Toast.makeText(this, "下载启动失败: " + ex.getMessage(), Toast.LENGTH_LONG).show();
        }
    }

    private void openViewerApp() {
        if ("x11".equals(selectedDisplay)) {
            Intent x11 = getPackageManager().getLaunchIntentForPackage("com.termux.x11");
            if (x11 != null) {
                startActivity(x11);
                return;
            }
            Toast.makeText(this, "未检测到 Termux:X11，请先安装或切换到 VNC 模式", Toast.LENGTH_LONG).show();
            return;
        }
        try {
            Intent vnc = new Intent(Intent.ACTION_VIEW, Uri.parse("vnc://127.0.0.1:5901"));
            startActivity(vnc);
        } catch (Exception ex) {
            Toast.makeText(this, "请安装 AVNC / RealVNC 并连接 127.0.0.1:5901", Toast.LENGTH_LONG).show();
        }
    }

    private void pickLocalImage() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        startActivityForResult(intent, REQ_PICK_IMG);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_PICK_IMG && resultCode == RESULT_OK && data != null && data.getData() != null) {
            customImgHint = data.getData().toString();
            Toast.makeText(this, "已选择本地镜像（请确保文件位于 Download/WMOS/wmos.img）", Toast.LENGTH_LONG).show();
            refreshUi();
        } else if (requestCode == REQ_PICK_DROP_FILE && resultCode == RESULT_OK && data != null && data.getData() != null) {
            sendFileViaAirDrop(data.getData());
        }
    }

    private String targetPeerIp() {
        String ip = peerIpInput != null ? peerIpInput.getText().toString().trim() : "";
        return ip.isEmpty() ? "255.255.255.255" : ip;
    }

    private void setSuperdevStatus(final String msg, final String colorHex) {
        runOnUiThread(() -> {
            if (superdevStatus != null) {
                superdevStatus.setText(msg);
                superdevStatus.setTextColor(Color.parseColor(colorHex));
            }
        });
    }

    private void runSuperdevDiscover() {
        final String ip = targetPeerIp();
        setSuperdevStatus("正在局域网发现 WMOS (" + ip + ":19996)...", "#7DD3FC");
        new Thread(() -> {
            DatagramSocket sock = null;
            try {
                sock = new DatagramSocket();
                sock.setBroadcast(true);
                sock.setSoTimeout(2500);
                String name = Build.MODEL != null ? Build.MODEL.replace('\n', ' ') : "Android-Phone";
                String hello = "WMOS-SD1\nTYPE:HELLO\nID:AND-APP\nNAME:" + name + "\nFORM:phone\nTCP:" + SUPERDEV_TCP_PORT + "\n";
                byte[] payload = hello.getBytes(StandardCharsets.UTF_8);
                InetAddress dst = InetAddress.getByName(ip);
                sock.send(new DatagramPacket(payload, payload.length, dst, SUPERDEV_UDP_PORT));
                if (!"255.255.255.255".equals(ip)) {
                    try {
                        InetAddress bcast = InetAddress.getByName("255.255.255.255");
                        sock.send(new DatagramPacket(payload, payload.length, bcast, SUPERDEV_UDP_PORT));
                    } catch (Exception ignored) {
                    }
                }
                byte[] buf = new byte[1024];
                DatagramPacket rx = new DatagramPacket(buf, buf.length);
                sock.receive(rx);
                String reply = new String(rx.getData(), 0, rx.getLength(), StandardCharsets.UTF_8);
                final String foundIp = rx.getAddress().getHostAddress();
                String foundName = "WMOS";
                for (String line : reply.split("\n")) {
                    if (line.startsWith("NAME:")) {
                        foundName = line.substring(5).trim();
                    }
                }
                final String msg = "已发现设备: " + foundName + " (" + foundIp + ")";
                runOnUiThread(() -> {
                    if (peerIpInput != null && foundIp != null && !foundIp.isEmpty()) {
                        peerIpInput.setText(foundIp);
                    }
                    setSuperdevStatus(msg, "#6EE7B7");
                });
            } catch (Exception ex) {
                setSuperdevStatus("未收到局域网回复 (" + ip + ")，请确认电脑 WMOS 已联网", "#FBBF24");
            } finally {
                if (sock != null) sock.close();
            }
        }).start();
    }

    private void runSuperdevPushClip() {
        ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        String text = "";
        if (cm != null && cm.hasPrimaryClip() && cm.getPrimaryClip() != null && cm.getPrimaryClip().getItemCount() > 0) {
            CharSequence cs = cm.getPrimaryClip().getItemAt(0).coerceToText(this);
            if (cs != null) text = cs.toString();
        }
        if (text.trim().isEmpty()) {
            text = "Hello from Android WMOS Launcher v" + WMOS_VERSION;
        }
        final String clipPayload = text.length() > 512 ? text.substring(0, 512) : text;
        final String ip = targetPeerIp();
        setSuperdevStatus("正在推送剪贴板至 " + ip + ":19996...", "#7DD3FC");
        new Thread(() -> {
            DatagramSocket sock = null;
            try {
                sock = new DatagramSocket();
                String name = Build.MODEL != null ? Build.MODEL.replace('\n', ' ') : "Android-Phone";
                String pktStr = "WMOS-SD1\nTYPE:CLIP\nFROM:" + name + "\nTEXT:" + clipPayload.replace('\n', ' ') + "\n";
                byte[] payload = pktStr.getBytes(StandardCharsets.UTF_8);
                sock.send(new DatagramPacket(payload, payload.length, InetAddress.getByName(ip), SUPERDEV_UDP_PORT));
                setSuperdevStatus("通用剪贴板已发送至 " + ip + " (" + payload.length + " B)", "#6EE7B7");
            } catch (Exception ex) {
                setSuperdevStatus("剪贴板推送失败: " + ex.getMessage(), "#F87171");
            } finally {
                if (sock != null) sock.close();
            }
        }).start();
    }

    private void pickFileForAirDrop() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        startActivityForResult(intent, REQ_PICK_DROP_FILE);
    }

    private String queryDisplayName(Uri uri) {
        String fallback = "android_drop.bin";
        Cursor c = null;
        try {
            c = getContentResolver().query(uri, null, null, null, null);
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) {
                    String n = c.getString(idx);
                    if (n != null && !n.trim().isEmpty()) {
                        return n.replace('/', '_').replace('\\', '_').replace('\n', '_');
                    }
                }
            }
        } catch (Exception ignored) {
        } finally {
            if (c != null) c.close();
        }
        return fallback;
    }

    private void sendFileViaAirDrop(final Uri fileUri) {
        final String ip = targetPeerIp();
        final String fileName = queryDisplayName(fileUri);
        setSuperdevStatus("正在隔空投送 " + fileName + " -> " + ip + ":19997...", "#7DD3FC");
        new Thread(() -> {
            Socket tcp = null;
            try {
                ByteArrayOutputStream baos = new ByteArrayOutputStream();
                InputStream in = getContentResolver().openInputStream(fileUri);
                if (in == null) {
                    setSuperdevStatus("无法读取选中的文件", "#F87171");
                    return;
                }
                byte[] buf = new byte[4096];
                int n;
                while ((n = in.read(buf)) > 0 && baos.size() < 2 * 1024 * 1024) {
                    baos.write(buf, 0, n);
                }
                in.close();
                byte[] data = baos.toByteArray();
                String name = Build.MODEL != null ? Build.MODEL.replace('\n', ' ') : "Android-Phone";
                String hdr = "WMOS-DROP1\nFROM:" + name + "\nFILE:" + fileName + "\nSIZE:" + data.length + "\n\n";
                tcp = new Socket();
                tcp.connect(new InetSocketAddress(ip, SUPERDEV_TCP_PORT), 4000);
                tcp.setSoTimeout(5000);
                OutputStream out = tcp.getOutputStream();
                out.write(hdr.getBytes(StandardCharsets.UTF_8));
                out.write(data);
                out.flush();
                byte[] replyBuf = new byte[128];
                int rlen = tcp.getInputStream().read(replyBuf);
                String reply = rlen > 0 ? new String(replyBuf, 0, rlen, StandardCharsets.UTF_8).trim() : "OK";
                setSuperdevStatus("隔空投送成功: " + fileName + " (" + data.length + " B) [" + reply + "]", "#6EE7B7");
            } catch (Exception ex) {
                setSuperdevStatus("隔空投送失败: " + ex.getMessage(), "#F87171");
            } finally {
                if (tcp != null) {
                    try { tcp.close(); } catch (Exception ignored) {}
                }
            }
        }).start();
    }

    private void copySetupCommand() {
        copyToClipboard(buildFirstTimeSetupCommand());
        Toast.makeText(this, "已复制 Termux 一键初始化 + 启动 WMOS 命令到剪贴板", Toast.LENGTH_LONG).show();
    }

    private void copyToClipboard(String text) {
        ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm != null) {
            cm.setPrimaryClip(ClipData.newPlainText("WMOS Launch Command", text));
        }
    }

    private boolean isInstalled(String pkg) {
        try {
            getPackageManager().getPackageInfo(pkg, 0);
            return true;
        } catch (PackageManager.NameNotFoundException e) {
            return false;
        }
    }

    private LinearLayout card() {
        LinearLayout ll = new LinearLayout(this);
        ll.setOrientation(LinearLayout.VERTICAL);
        ll.setBackground(roundRect("#141B2D", "#26334F", 18));
        ll.setPadding(dp(14), dp(14), dp(14), dp(14));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.bottomMargin = dp(12);
        ll.setLayoutParams(lp);
        return ll;
    }

    private LinearLayout hRow() {
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.topMargin = dp(10);
        row.setLayoutParams(lp);
        return row;
    }

    private LinearLayout.LayoutParams weightLp(int rightMarginDp) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.0f);
        lp.rightMargin = dp(rightMarginDp);
        return lp;
    }

    private TextView label(String text, int sp, String hex, boolean bold) {
        TextView tv = new TextView(this);
        tv.setText(text);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, sp);
        tv.setTextColor(Color.parseColor(hex));
        if (bold) tv.setTypeface(null, Typeface.BOLD);
        return tv;
    }

    private TextView pillButton(String text, boolean active) {
        TextView tv = label(text, 12, "#FFFFFF", true);
        tv.setGravity(Gravity.CENTER);
        tv.setPadding(dp(8), dp(10), dp(8), dp(10));
        stylePill(tv, active);
        return tv;
    }

    private void stylePill(TextView tv, boolean active) {
        tv.setBackground(roundRect(active ? "#0A84FF" : "#1E2942", active ? "#60A5FA" : "#334155", 12));
        tv.setTextColor(Color.parseColor(active ? "#FFFFFF" : "#CBD5E1"));
    }

    private TextView actionButton(String text, String bgHex, View.OnClickListener listener) {
        TextView tv = label(text, 14, "#FFFFFF", true);
        tv.setGravity(Gravity.CENTER);
        tv.setPadding(dp(12), dp(13), dp(12), dp(13));
        tv.setBackground(roundRect(bgHex, "#475569", 14));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.bottomMargin = dp(10);
        tv.setLayoutParams(lp);
        tv.setOnClickListener(listener);
        return tv;
    }

    private GradientDrawable roundRect(String fillHex, String strokeHex, int radiusDp) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(Color.parseColor(fillHex));
        d.setCornerRadius(dp(radiusDp));
        d.setStroke(dp(1), Color.parseColor(strokeHex));
        return d;
    }

    private int dp(int v) {
        return (int) TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics());
    }
}
