# 舞萌二维码 · Android

一个使用 Kotlin、Rust/JNI 和 ZXing 的 Android 项目。支持在本地打开舞萌二维码图片，以 DXPASS 风格展示原图，离线识别并复制 `SGWCMAID` 内容。

- **离线版**不声明联网权限，可以导入图片或使用内置样例。
- **实验版**尝试使用 `agent-wechat` 的 Rust 协议库登录隔离测试号。预期流程是登录后只读核验公众号菜单、手动提交一次并接收图片。现有真机记录在确认扫码后的会话交换被服务端拒绝，公众号取图端到端尚未验证。实验版不会自动重试，不支持导入其他设备的会话。

## 在 Windows 上构建

准备 Git、JDK 17、Rust 1.93.1、`cargo-ndk` 4.1.2、Android SDK Platform 35、Build Tools 34.0.0 和 NDK `28.2.13676358`（r28c）。如工具未安装在默认目录，构建前设置 `JAVA_HOME`、`ANDROID_HOME` 和 `ANDROID_NDK_HOME`。项目支持 `arm64-v8a`，最低 Android 8.0（API 26）。

从本仓库根目录运行以下 PowerShell 命令。上游源码作为本地依赖单独检出，本仓库提交的是应用代码和 Android 兼容补丁。

```powershell
git clone https://github.com/thisnick/agent-wechat.git agent-wechat-main
git -C agent-wechat-main switch --detach 45633064b92b8b677be0a02a4982883a54088609
$patch = (Resolve-Path .\android\native\patches\wechat-platform-android.patch).Path
git -C agent-wechat-main apply --check --directory=packages/native-client-rust $patch
git -C agent-wechat-main apply --directory=packages/native-client-rust $patch

rustup toolchain install 1.93.1
rustup target add --toolchain 1.93.1 aarch64-linux-android
cargo +1.93.1 install cargo-ndk --version 4.1.2 --locked

.\android\build-debug.ps1 -Mode Offline
# 需要实验联网入口时，再构建此变体：
.\android\build-debug.ps1 -Mode Experimental
```

生成的 APK 位于 `android/app/build/outputs/apk/<offline|experimental>/debug/`。Rust 桥接单测：

```powershell
cargo +1.93.1 test --locked --manifest-path android/native/Cargo.toml --lib
```

Rust 协议依赖来自 [agent-wechat](https://github.com/thisnick/agent-wechat)，移植部分的上游 MIT 许可见 [LICENSE-upstream](android/native/LICENSE-upstream)。
