# 项目约定（system_install_tool_forRust / sks_installer）

## 工作流铁律

- **每次修改代码后都要「发布」**：用户明确要求「每次修完之后，都进行发布」。
  发布 = `cargo build --release`，产物为 `target/release/sks_installer.exe`，
  构建完成后核对产物时间戳晚于改动源码，并告知用户产物路径与大小。
- 发布前必须 `cargo test` 通过；改 UI 布局时还要用
  `SKS_UI_VIEWPORT=1366x768 / 800x600` 启动 + `PrintWindow` 截图复核，两种档位都不能裁切。
- 不修改用户未要求的配置项语义；`config.ini` 为全局配置，方案文件（bat）只存布尔开关。

## 技术要点

- Rust + fltk 1.4（fltk-bundled），Windows 专用；release profile：opt-level=3 / lto=thin / strip。
- `assets/unattend.xml` 为模板，部署时内存渲染替换占位符（`%username%`、`%disable_firwall%`、`%run_after%` 等），
  再写入 `<Windows>\panther\unattend.xml` 与 `System32\sysprep\panther`。
- `%run_after%` 位于 `C:\Windows\Setup\Scripts\unattend-01.cmd`，由 FirstLogon.ps1 调用；
  勾选后替换为 `if exist "<path>" start "" /wait "<path>"`（`start` 的空标题参数不可省）。
- V2.1.0：调试工具**安装阶段直接复制**到 `<目标分区>:\Users\Public\Desktop\TestTools`
  （公共桌面、保留 `TestTools` 子文件夹）；不再经 `Windows\panther\TestTools` 中转，
  `FirstLogon.ps1` 也不再有 `Move-Item` 搬运块。应答文件本身仍写
  `<Windows>\panther\unattend.xml`（Windows 安装引擎约定位置，勿动）。
- `DEFAULT_RUN_AFTER` = `%PUBLIC%\Desktop\TestTools\run_after.bat`；旧 config.ini 里
  2.0.x 默认值 `%USERPROFILE%\Desktop\TestTools\run_after.bat` 加载时自动升级，
  用户自定义路径不动。三项（防火墙/复制工具/进系统后执行）联动勾选按用户要求保留。
- `build.rs` 主动定位 Windows SDK 的 `rc.exe` 并设 `RC_PATH`，避免 winresource 调用
  `reg.exe query` 被命令安全策略拦截导致构建失败；改 `Cargo.toml` 版本号会触发
  build script 重跑，这一步必须保持可用。
- 「进系统后执行」等镜像相关选项只在加载 install.wim / install.esd / *.iso 时可勾选，
  统一由 `update_image_dependent_options` 控制启停。
- **注入驱动功能已于 2026-11-20 整体移除**（`src/app/drivers.rs` 删除、`app/mod.rs`
  去掉模块声明、config.ini 三个键与 UI 复选框全部删除）。`InstallComplete` 的盘符
  参数仍保留覆盖式赋值（None 清空），因为 `optimize_system` 部署应答文件/复制工具
  仍需要它；旧 config.ini 里残留的 `InstallDrivers` / `DriverIndexer_Path` /
  `DriversPath` 会被忽略，且 `load()` 回写时自动清除（有单测固定）。
- **GHO 两模式修复引导**：`sync_gho_repair_boot` 按模式联动——硬盘还原**不勾 + 置灰**
  （整盘覆盖含 MBR/分区表/ESP/引导），分区还原**勾选 + 激活**；在
  `on_gho_mode_changed` / `set_gho_mode` 末尾 / `apply_scheme` 调用。方案里的
  `gho_repair_boot` 仅保留格式兼容，加载时按模式重置；执行条件仍是
  `restore_mode == "partition" && gho_repair_boot`。
  分区还原修复走 `repair_boot_like_install`：`wait_for_partition_letters` 严格识别 →
  `resolve_ghost_boot_letters` 按 Ghost 目标分区号定位 Windows、ESP 按类型找 →
  `boot::repair_boot`（bootsect + bcdboot /f all，与安装同款）；旧的
  `repair_boot_from_letters`（只跑 bcdboot）已删除。加载 GHO 方案时两个
  `RadioRoundButton` 不在同一 RadioGroup，必须**显式互斥**并调
  `on_gho_mode_changed`，否则两个模式同时显示选中、目标行不切换。
- 布局尺寸集中在 `src/ui/layout.rs`，`normal_keeps_legacy_heights` 等断言固定正常档高度，
  改行数需同步更新断言；紧凑档内容高度须 ≤510px（800×600 可用）。
- **规划分区对话框禁止动态增删行控件**（`src/ui/one_click.rs`，2026-11-20 修复闪退）：
  FLTK `Fl_Spinner` 内嵌输入是 `FL_WHEN_ENTER_KEY | FL_WHEN_RELEASE`，输完「分区数量」
  再点容量框时**失焦会再触发一次 callback**。旧实现每次改数量都 `parts_v.clear()`
  删除全部行重建，于是在 `FL_PUSH` 事件链里把「正在被点击、即将获得焦点」的 Input
  delete → 悬垂指针闪退。现改为：**一次性预建 MAX_ROWS=8 行**，之后只 `show/hide`
  行 Flex；`active_count: Rc<Cell<usize>>` 记录可见行数，`visible_count()` 做 clamp+
  按 rows_len 兜底，`update_remain` / `calc_rows` / 保存都只取 `rows[..count]`。
  Spinner callback 另有「数量未变则直接返回」的幂等守卫，所有 update 调用一律
  `try_borrow_mut()` 防重入 panic。`Fl_Flex::layout()` 会跳过隐藏子项（连间距都不占），
  可见行仍按 `fixed(row_h)` 排列，剩余留白在列表底部。**改这个对话框时不要再引入
  `clear()`/重建**。附带：切换数量不再清空已填容量。
- **规划分区一律裸 `assign`**（`one_click_partition` 已无 `fixed_letters` 参数），
  盘符由 diskpart 执行时自动分配、界面显示「盘符自动」，脚本/日志不写死字母。
  分区后由 `ui::app::wait_for_partition_letters` 轮询枚举（10×200ms）+ 按
  `PartitionInfo.number` 数字升序严格解析 ESP/系统分区；缺盘符用裸 `assign` 补分配，
  GPT 找不到 ESP 直接中止，**绝不**退化成「系统分区当引导分区」。`bcdboot` 仅在
  盘符可靠时带 `/s`，否则省略让系统自行定位 ESP。
- **主题切换的下拉框文字色**（`src/ui/theme.rs`）：`restyle_widget` 必须单独重映射
  `Choice::from_dyn_widget(&*w).text_color()`（MenuExt，非 label_color / InputExt）——
  `Fl_Choice` 在 Gtk scheme 下用它画当前选中项文字。漏掉会让深色→浅色后
  「镜像 / 系统安装硬盘」残留 `dark::TEXT` 近白字、落在浅底上看不清。
  `style_choice` 还需显式 `set_selection_color(SELECTION)` 覆盖默认 `FL_GRAY`
  （弹出菜单当前项/悬停项高亮底）。另：`Color::White == light::CARD`，
  `restyle_widget` 里 `label_color() != Color::White` 的跳过判断不可删（已有单测固定）。
- **深色配色基调（2026-11-20 三调定稿：亮 + 高饱和蓝）**：`theme.rs` 的
  `dark` 模块：主界面 `CARD #20336C`、渐变 `#3C52A8 → #24367C → #111938`、
  `BG #162246`、`GLASS_CARD #2B4288`、`INPUT_BG #2F4B96`、
  `BORDER #536EBC`、文字 `#F6F9FF`、次要 `#ACBFEC`、主色 `#3B7BFF`。
  用户偏好：**不要压到近黑、要明亮且饱和度高**（曾两次返工：第一次
  微调几个色阶 = 没变；第二次深靛蓝太暗）。**关键**：
  `src/ui/app.rs:292` 的 `main.set_color(theme::CARD)` 把整个主界面铺成
  CARD 单色，渐变只在标题栏/边缘可见——改配色时**优先改 CARD /
  GLASS_CARD / INPUT_BG 这些大面积色**。  改色只动这 21 个常量值，
  `ROLE_PAIRS` 引用常量会自动跟随；**21 个 RGB 必须两两互不相同、
  且不与任何 light 值相同**，否则 `remap_role_with` 按值查表会串角色。
- **按钮文字色（2026-11-20）**：`secondary_button` / `ghost_button` 与
  `disk_row.rs` 自绘「规划分区」按钮的文字色统一用 `theme::BUTTON_INK()`
  （深色 `dark::TEXT #F6F9FF` 近白、浅色 `light::PRIMARY #2563EB`）。
  **不要改回 `current::primary()`**：深色下按钮底是 `INPUT_BG #2F4B96` 亮蓝，
  蓝字蓝底对比度仅约 2.1:1、看不清。`primary_button` 始终 `Color::White`。
  **主题切换必须靠 `restyle_widget` 的 Button 分支**：`ROLE_PAIRS` 把
  `light::PRIMARY` 映射到深色仍是蓝色，浅色→深色切换后会变回蓝字；该分支
  按底色命中 `{input_bg, primary_soft, press_soft}` 识别次级/文字按钮，用
  `button_ink()` 覆盖重映射结果。新增按钮样式若复用软底，会自动被覆盖。
- **页脚右下角三个按钮尺寸**（`src/ui/app.rs`）：宽度由模块常量
  `FOOT_BTN_SAVE_W/LOAD_W/INSTALL_W`（100/80/116）控制，高度 =
  `foot_row_h - 2*FOOT_BTN_PAD_Y`（8 → 正常 36 / 紧凑 34）。
  **坑**：`Fl_Flex` 水平布局强制把子控件高度拉满整行，`fixed()` 只能定宽；
  让按钮变矮必须包一层子 Flex 并设上下 margins，直接改按钮 h() 无效。
  另：新增 FLTK 控件测试**不要再建 `app::App::default()`**，与 theme.rs
  已有的 App 测试并行会死锁（cargo test 挂起）。
- **截图复核的环境限制**：本机 DPI 缩放会放大内容，导致页脚被裁到窗口外，
  `PrintWindow` / 全屏抓取都拍不到右下角按钮；改页脚时优先用 FLTK
  `Flex::layout()` 测试断言控件尺寸，别只依赖截图。
