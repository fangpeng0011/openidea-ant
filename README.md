# Ant — OpenIDEA 的 Apache Ant 插件

`xbpro.ant` 是面向 OpenIDEA 的 Apache Ant 构建工具插件：**独立实现，参考/借鉴 JetBrains IDEA 的 Ant 插件（`AntSupport`）的功能与交互设计**。本插件不包含 JetBrains 的源代码，与 JetBrains 公司无关联，也不代表 JetBrains 的认可或背书。Apache Ant 是 Apache Software Foundation 的商标。

- 插件 ID：`xbpro.ant`
- 发布者：`xbpro`（GitHub：[fangpeng0011](https://github.com/fangpeng0011)）
- 源码仓库：[fangpeng0011/openidea-ant](https://github.com/fangpeng0011/openidea-ant)
- 许可证：Apache-2.0

## English overview

Ant (`xbpro.ant`) is an independent OpenIDEA plugin whose features and interaction are inspired by JetBrains IDEA's Ant plugin (`AntSupport`). It is not affiliated with or endorsed by JetBrains and contains no JetBrains source code. It provides an Ant tool window, a Build File Properties dialog, Ant Build and per-target run configurations, XML editing support, rename refactoring and Antlib discovery.

## 功能

- **Ant 工具窗口**：显示构建文件与目标，支持筛选目标、全部展开/折叠和 Meta Target 构建序列。
- **Build File Properties 对话框**：按构建文件配置属性、目标过滤模式和执行设置（JVM 参数、classpath、Ant 选项）。
- **运行配置**：导出默认配置与按目标配置（如 `Ant: build.xml › compile`），可在 Before Launch / Run Another Configuration 中选择具体目标；支持 `ANT_OPTS` 与 `-D` 属性。
- **兼容 IDEA 配置**：读取 `.idea/ant.xml` 中登记的构建文件；`+` 可从项目 XML 中选择要加入的构建文件。
- **编辑器功能**：Ant 标签/任务/属性补全、跳转、悬停文档、诊断、快速修复和 gutter 运行按钮。
- **重命名**：跨 import 的目标重命名，以及构建文件与 `.properties` 之间的属性联动重命名。
- **Antlib 发现**：解析 taskdef/typedef 引用的 Antlib JAR 中的任务、类型和宏定义。
- **属性求值**：支持常见 `<condition>` 的静态求值和按需运行的 Ant 属性转储。

## 安装与使用

- 需要 OpenIDEA 0.1.64 或更新版本（插件 API 1.27）、Apache Ant 1.10.x 和 JDK。
- 市场用户可在 **Settings › Plugins** 中安装；本地构建可使用 `dist/` 下的开发安装包或经签名的发布包。
- 在 **Settings › Plugins › Ant** 中批准权限，并将 `process:ant` 指向你的 Ant 启动器（如 `ant.bat` 或 `ant`）。OpenIDEA 会按路径和内容哈希固定该程序。
- 如果环境中设置了 `ANT_HOME`，它必须指向有效的 Ant 安装目录。

## 权限说明

- `project.read`：读取项目中的 Ant 构建文件、属性文件和 `.idea/ant.xml`，用于目标列表、补全、导航和诊断。
- `events`：在项目文件变化时刷新工具窗口和相关编辑器状态。
- `storage`：保存每个项目的构建文件列表、Meta Target 和每个构建文件的设置。
- `process:ant`（高风险）：仅用于在用户主动运行目标时调用用户批准的 Ant 可执行文件，以及通过临时 wrapper 求值构建属性。该插件不申请网络权限，不下载或捆绑 Ant，也不启动任意 shell 命令。

## 开发

需要 Rust 工具链与 `wasm32-wasip2` target：

```powershell
cargo test
./build.ps1            # 运行测试、构建 wasm、生成未签名开发包
./build.ps1 -SkipTests # 跳过测试
```

- 构建脚本使用 PATH 中的 `cargo`；可通过环境变量 `CARGO` 指定 cargo 路径，通过 `RUSTUP_TOOLCHAIN` 指定工具链。
- 发布包使用 `openidea-plugin` 工具以发布者私钥签名；私钥不会提交到仓库。
- 内置元数据位于 `src/builtin_meta.rs`，可用 `scripts/gen_ant_metadata.py` 重新生成（可选环境变量 `ANT_DIST` 指向 Ant 1.10.15 发行版目录）。

## 许可证与归属

本项目采用 Apache-2.0（见 [LICENSE](LICENSE)）。`src/builtin_meta.rs` 的任务/类型/属性文档来自 Apache Ant 1.10.15 发行版（Apache-2.0）；`vendor/` 中的第三方依赖保留各自许可证；`vendored-sdk/` 为 OpenIDEA 插件 SDK。
