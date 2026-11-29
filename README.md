# Lumina

Windows 11 托盘小工具：自动切换浅色/深色主题（PowerToys *Light Switch* 风格）+ 显示器亮度与音频输出控制（*Power Display* 风格），界面全部由代码手绘在 Mica Alt 背景上。

## 功能

### 主题自动切换
- 按日出/日落（本地太阳时计算，可设纬度/经度）自动切换系统浅色/深色主题
- 日出、日落偏移可调（单位：分钟，±720）
- 启动时立即校正：关机错过切换时间点，开机后会直接切到当前时段应有的主题
- **手动优先**：手动切换后保持手动选择，直到下一个日程切换点才交还给自动调度
- 应用方式：仅颜色 / 完整主题文件
- 全局快捷键 `Ctrl+Alt+D` 立即切换

### 亮度与音频（小窗）
- 左键点击托盘图标打开
- 每台显示器独立亮度滑块，DDC/CI 写入带节流（内屏 30 ms / DDC 60 ms）
- 内屏走 `\\.\LCD` IOCTL，外接屏走 DDC/CI
- 音频输出设备列表，点击即切换默认播放设备`r`n- 音频输出按名称排序（与当前选中无关，不会因切换而置顶），当前默认设备以带阴影的卡片高亮
- 底栏三个按钮：立即切换深浅色 / 刷新设备 / 打开设置
- 设备列表缓存：重复打开小窗仅需 8–16 ms（刷新按钮或显示器/音频变更时重新枚举）

### 界面
- Mica Alt 系统背景（`DWMSBT_TABBEDWINDOW`），手工绘制的浅色/深色配色
- 自绘控件：开关、滑块、分段选择器、数字步进框、快捷键键帽
- Pulse 风格动效：使用系统合成时钟驱动的帧泵（`DCompositionWaitForCompositorClock`），动画曲线集中定义在 `src/motion.rs`
- 剪影式应用图标，完全由 `src/icon.rs` 的 SDF 代码绘制，无图片依赖

## 构建

需要 Rust 1.80+（使用 `windows` crate 0.59）：

```powershell
cargo build --release
```

产物：`target\release\lumina.exe`（约 390 KB，无运行时依赖）。

## 运行

```powershell
.\target\release\lumina.exe           # 常驻托盘
.\target\release\lumina.exe --flyout  # 启动并直接打开小窗
```

配置文件与日志位于 exe 同目录：`lumina.json`、`lumina.log`。

### 自检

```powershell
.\target\release\lumina.exe --selftest      # 11 项环境/配置/图标/设备检查
.\target\release\lumina.exe --theme-test    # 主题切换往返验证
.\target\release\lumina.exe --display-test  # 显示器亮度读取
.\target\release\lumina.exe --audio-test    # 音频设备枚举
```

## 目录结构

```
src/
  main.rs     应用入口、窗口、绘制、调度、交互
  config.rs   配置读写（%EXE%/lumina.json）
  theme.rs    太阳时计算、主题应用、状态文案
  display.rs  显示器枚举与 DDC/CI 亮度
  audio.rs    音频输出枚举与默认设备切换
  render.rs   D3D11 + DirectComposition + Direct2D 渲染器
  ui.rs       自绘控件与配色
  icon.rs     SDF 程序化图标（托盘 / 窗口 / 任务栏）
  motion.rs   缓动曲线与补间
  pump.rs     合成时钟帧泵
```

## 截图

| 主窗口 | 小窗 |
|---|---|
| ![主窗口](docs/main.png) | ![小窗](docs/flyout.png) |

## 说明

- 主题调度逻辑包含“手动覆盖窗口”：手动切换会一直保持到下一个日程切换点，随后恢复自动调度。
- 亮度写入在后台线程执行，不会阻塞 UI。
- 单实例：重复启动程序会激活已运行的窗口（带 `--flyout` 时直接打开小窗），不会产生第二个托盘图标或调度器。
- 标题栏按钮自绘但仍返回原生非客户区命中码（HTCLOSE/HTMAXBUTTON/HTMINBUTTON），窗口保留 WS_CAPTION、去掉 WS_SYSMENU，所以最大化按钮悬停时 Windows 的吸附布局（Snap Layouts）浮窗仍然可用。
- 系统要求：Windows 11（Mica Alt 需要 22H2+，DDC/CI 需要显示器支持）。
