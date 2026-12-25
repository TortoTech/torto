# 核心依赖已知问题

- 最近更新：2026-12-25
- 范围：当前工作区仍需跟踪的依赖问题、兼容措施和待验证事项；版本以 `Cargo.lock` 为准。
- 维护方式：直接更新各条目的当前结论，不追加按日期排列的排查日志、旧版本快照和已完成的升级过程。已解决且无需兼容措施的问题删除。

只有上游修复进入实际使用版本，并在移除对应兼容措施后通过相关回归，才撤销本地处理。上游 issue 关闭或依赖版本号更新本身不能替代验证。

## 字体依赖多版本：暂缓修改

当前仅升级已发布的组件，仍不能统一 Skrifa 和 fontdb。按当前决定先记录，暂不修改这些依赖或引入新的兼容补丁。

### 当前依赖来源

| 依赖版本 | 引入方 |
| --- | --- |
| Skrifa 0.44.0 | egui_system_font_provider / epaint 0.37.0、glifo 0.4.0、parley_engine 0.12.0、usvg 0.48.1 |
| Skrifa 0.48.0 | Torto 桌面端、formats、layout 的直接依赖 |
| Skrifa 0.49.0 | vello_cpu 0.4.0 的可选依赖 glifo 0.5.0，仅锁文件中存在，默认工作区未启用 |
| Skrifa 0.50.0 | Vello / vello_encoding 0.12.1、hayro-font 0.6.0 |
| fontdb 0.23.0 | mermaid-rs-renderer 0.3.1 |
| fontdb 0.24.0 | Torto 桌面端、formats 的直接依赖，以及 usvg 0.48.1 |

Fontique 已统一为 0.12.0；系统字体提供器的本地改动仅调整依赖清单，继续保留后台字体查询、缺字回退和原生彩色 Emoji。维护说明见 [provider 补丁](../third_party/egui_system_font_provider/PATCH.md)。

### Skrifa 的上游升级进展

Vello 和 Hayro 现已共用 Skrifa 0.50。egui、Parley 和 usvg 等仍依赖较早版本。

| 组件 | 正式版与迁移条件 |
| --- | --- |
| Parley / Engine | [0.14.0](https://docs.rs/crate/parley/0.14.0) 使用 Fontique 0.14、HarfRust 0.16，支持断行后重塑。需要迁移行内对象、对齐接口及字体提供器。 |
| Vello / glifo | [Vello 0.12.1](https://github.com/linebender/vello/releases/tag/v0.12.1) 和 glifo 0.6 已采用 Skrifa 0.50。Vello 上游仍用 wgpu 30，项目保留 wgpu 31 适配和空闲缓冲池回收。 |
| resvg / usvg | [usvg 0.51.0](https://docs.rs/crate/usvg/0.51.0) 使用 Skrifa 0.50 和 fontdb 0.24。试编译发现 `Options::fontdb` 已移除，需调整字体传入方式并验证 SVG 中的中文和回退字体。 |
| Hayro | [0.10.0](https://docs.rs/crate/hayro/0.10.0) 通过 hayro-font 0.6 使用 Skrifa 0.50。保留非隔离透明组背景混合、独立图像导出和限制跨页缓存的本地补丁。 |
| egui / epaint / 系统字体提供器 | [0.38.1](https://docs.rs/crate/egui_system_font_provider/0.38.1) 使用 Skrifa 0.49 和 Fontique 0.13，egui-wgpu 仍依赖 wgpu 30。暂时保留 0.37 系列及其本地补丁。 |

升级后须回归正文排版、PDF、SVG、中文和 Emoji，并实测 Release 体积。不能仅按依赖版本数量推算体积变化。

### fontdb 的统一条件

[Mermaid](https://github.com/1jehuang/mermaid-rs-renderer/blob/master/Cargo.toml) 仍使用 fontdb 0.23。升级该依赖后应回归 Mermaid 文字测量。

## MathRax 的 MathML 兼容范围

[0.2.0](https://github.com/TortoTech/mathrax/releases/tag/v0.2.0) 已能渲染伸缩箭头。通过 Torto 的公式渲染入口验证，`maction`、只有 `annotation` 的 `semantics` 和 Content MathML 的 `apply` 仍会返回不支持的诊断。保留 Presentation MathML 优先、失败后尝试已有 TeX 注解的路径，避免输出不完整的公式。回归见 `native_math_wins_and_unsupported_math_tries_tex_annotation` 和 `unsupported_tex_never_returns_partial_math`。

## Vello：仅含点阵的正文字体

[Vello 0.12.1](https://github.com/linebender/vello/pull/2122) 遇到不支持的单色和灰度点阵时可回退到轮廓。宋体和新宋体等带轮廓的字体可参与正文选择。`crates/layout/src/lib.rs::has_only_bitmap_glyphs` 仍过滤带点阵表且没有有效长度的 glyf、CFF 或 CFF2 轮廓表的字体。跟踪 [Fontations #1639](https://github.com/googlefonts/fontations/issues/1639)，待点阵解码可用后再验证纯点阵字体。

## macOS 空闲时复制事件代理反复唤醒主线程

winit 0.30.13 的 macOS 实现在每次复制 `EventLoopProxy` 时创建并注册新的 `CFRunLoopSource`，随后调用 `CFRunLoopWakeUp`。Torto 在 `about_to_wait` 中为后台任务准备回调时也会复制代理，导致书架和阅读窗口在空闲时持续占用约一个 CPU 核心。

[本地补丁](../third_party/winit/src/platform_impl/macos/event_loop.rs) 让同一消息队列的代理副本复用唤醒源。发送消息时仍先入队，再发出信号并唤醒主线程。

[0.30.x 维护分支](https://github.com/rust-windowing/winit/blob/e9809ef54b18499bb4f2cac945719ecc2a61061b/src/platform_impl/macos/event_loop.rs#L442-L470) 仍在复制时注册新源。[0.31.0-beta.5](https://github.com/rust-windowing/winit/blob/b3ae182325380e092d003f72c9268cda182df0b5/winit-core/src/event_loop/mod.rs#L501-L532) 通过 `Arc` 共享代理，使用 `wake_up` 和 `proxy_wake_up`。迁移时需同步适配 egui-winit 和应用的消息队列，确保多次唤醒被合并时仍能处理所有已入队的消息。

在 Apple M6 上用普通 Release 构建启动后等待 18 秒，再采样 10 秒。本地补丁将书架、EPUB、原版和重排 PDF 的平均单核占用从约 100% 降至 0%～0.3%。另用 0.31.0-beta.5 独立测试事件循环，未复现空转，4 个线程发出的 600 条消息全部收到。Torto 尚未迁移至该版本。

升级 winit 时，先确认复制代理不会唤醒主线程。移除补丁后，在 macOS 普通 Release 构建中复测书架、EPUB 和 PDF 的空闲占用，并检查并发任务完成后窗口能自动刷新。启动冒烟测试会定期主动唤醒窗口，不能用来测量静置占用。

## Windows 自定义标题栏导致窗口每次重启变大

在 96 DPI 的 Windows 测试环境中，将独立配置的 `window-state.json` 设为 `{"width":1000,"height":720}`。不调整窗口，每次正常退出后重新启动。修复前三次启动的客户区依次为 1016×759、1032×798、1048×837。每次增加的尺寸取决于系统边框和 DPI。

winit 按原生标题栏和边框计算初始外框。[Torto 的自定义窗口框架](../crates/windows-window-background/src/frame.rs) 接管 `WM_NCCALCSIZE` 后，客户区填满外框。沿用初始外框会把系统边框计入下次保存的客户区尺寸。[windows_startup_rect](../apps/desktop/src/platform/application.rs) 在自定义框架安装后，将保存的逻辑尺寸按当前 DPI 转为物理尺寸，再按显示器工作区限制大小并居中。此处理保留用户上次保存的尺寸，不推算旧版累计增加的像素数。

在 96 DPI 实机上，Vulkan 和 DX12 连续三次启动都保持 1000×720。调整为 1111×777 后，最小化还原、最大化还原及重启均保持该尺寸。超出工作区的窗口会缩至工作区范围。

升级 winit 或更换自定义框架时，运行 `cargo test --locked -p rebook-desktop windows_startup_`，覆盖 100%、125%、150% 和 200% 缩放及工作区边界。准备撤销兼容处理时，须先用未包含该处理的构建在实机上重复上述测试，确认客户区尺寸稳定且窗口不超出工作区。

## Windows：全屏、输入法和窗口缩放时的黑帧

- 当前状态：winit 0.30.13 / wgpu 31.0.1 继续保留本地措施。[winit #3730](https://github.com/rust-windowing/winit/issues/3730)、[wgpu #5374](https://github.com/gfx-rs/wgpu/issues/5374) 开放，属于相关窗口/呈现问题，未证实是 Torto 全屏 + IME 场景的完全相同根因。
- 当前处理：`apps/desktop/src/platform/application.rs` 在 Windows 使用普通无装饰窗口模拟全屏，保存并恢复原窗口状态；尺寸/DPI 事件内提交完整 UI 帧。`platform/gpu.rs` 同帧重试失效 surface；`crates/windows-window-background` 让原生后备背景跟随主题。
- 撤销条件：对应上游路径修复后，分别验证 F11、批注/聊天中的中英文输入法、拖动缩放、最大化/还原、多显示器与不同 DPI；无黑帧、旧帧拉伸或窗口恢复异常后，才移除对应措施。不能用 macOS 启动检查替代 Windows 验证。

## Parley：两端对齐文本的选区宽度不足

- 当前状态：Parley / Engine 0.12.0 仍需本地选区修正；上游 [#396](https://github.com/linebender/parley/issues/396) 开放。
- 现象：跨行选择两端对齐正文时，中间完整行的高亮短于实际文字。
- 当前处理：`crates/renderer/src/lib.rs::ShapedTextRegion::selection_rects` 对完整行按换行原因修正宽度，部分选择仍使用上游几何。
- 撤销条件：移除修正后通过 `selection_covers_the_visual_width_of_justified_middle_lines`、`wrapped_mixed_text_uses_line_width_while_the_last_line_stays_content_sized`，并验证真实 EPUB 的跨行选择。

## Parley：迁移断行后局部重塑（Reshaping）API

- 当前状态：项目仍使用 Parley / Engine 0.12.0。上游 [#908](https://github.com/linebender/parley/pull/908) 和 [#930](https://github.com/linebender/parley/pull/930) 已合入 0.14.0。可用 `Reshaper::measure_start`、`measure_end` 评估候选断点的宽度变化。软连字符的断行渲染 [#827](https://github.com/linebender/parley/pull/827) 仍未合并，保留现有连字符逻辑。
- 现象：Knuth-Plass 在连字符候选点断行时，若断点切开连字（ligature）或字距（kerning），无法像 Typst/TeX 那样在 DP 阶段按需局部重塑词级 `pre`/`post` 切片，只能通过外层 `shaping_breaks` 重塑循环逼近收敛；在长段落与特定字号/边距组合下，外层迭代可能出现 2-cycle 震荡并回退到无连字符断行（对应 [Torto #152](https://github.com/TortoTech/torto/issues/152)）。
- 当前处理：`crates/layout/src/lib.rs::shape_text_with_sources` 将 shaping-fence 迭代上限放宽至 8 轮，并记录 `seen_breaks`；检测到重复断行集合时对 shaping fences 取单调并集以打破震荡，且新选断行点已被现有 fences 覆盖时直接收敛。
- 撤销条件：迁移到新版行内对象和对齐接口后，评估改为一次性 DP + 断点局部重塑并移除外层不动点迭代，同时确保 `rebook-layout` 连字符回归（含 `converged_hyphen_plan_reuse_matches_full_replanning_geometry`、`sentence_hyphens_survive_ligature_reshaping_and_replanning`）及长段落多宽度实测全部通过。

## egui/epaint：紧凑圆角控件的羽化角线

- 当前状态：egui / epaint 0.37.0 仍保留局部绘制；相关 [#2735](https://github.com/emilk/egui/issues/2735)、[#7424](https://github.com/emilk/egui/issues/7424) 开放，尚非 Torto 场景的一一对应复现。
- 当前处理：`apps/desktop/src/ui/mod.rs` 保留全局抗锯齿和像素对齐；`paint_compact_rounded_background` 对单层圆角背景内缩半个羽化宽度，避免角落残线。
- 撤销条件：上游修复后通过 `rounded_controls_keep_pixel_snapping_and_antialiasing`、`compact_rounding_contains_the_feathering_fringe`，并检查 Windows 多档 DPI 下的 hover、选中和透明背景。

## egui_commonmark/egui：跨组件及离屏文字选区

- 当前状态：egui_commonmark/backend 0.26.0、egui 0.37.0 继续保留处理；跨组件选区 [#80](https://github.com/lampsitter/egui_commonmark/issues/80) 开放。离屏端点问题由当前源码确认，尚无专门的上游跟踪 issue。
- 当前处理：backend 的纯布局换行不可选，避免选区覆盖列表标记；`reader/chat_markdown.rs` 先测量表格整行高度，再统一绘制单元格。`third_party/egui/src/widgets/label.rs` 在存在跨标签选区时继续登记离屏标签，绘制仍受视口裁剪。
- 撤销条件：上游可替代相应行为后，分别验证多段/多级列表选择、窄侧栏表格、拖动自动滚动、松开后保留及完整复制。表格回归为 `markdown_table_row_height_follows_the_tallest_wrapped_cell`。

## egui：目录底部抖动及程序化定位

- 当前状态：egui 0.37.0 仍使用本地虚拟化；[#1787](https://github.com/emilk/egui/issues/1787)、[#3268](https://github.com/emilk/egui/issues/3268) 开放。
- 当前处理：`apps/desktop/src/reader/egui_view.rs::stable_virtual_row_range` 截断尾行而不向前补行；目录使用 `show_viewport` 仅布局可见行，离屏活动项用目标矩形滚动定位。
- 撤销条件：恢复上游 `show_rows` 后，通过 `virtual_toc_range_does_not_backfill_rows_at_the_bottom_boundary`，并验证长目录底部点击、远端定位与滚动动画。

## egui：合法布局触发 ID/矩形诊断误报

- 当前状态：egui 0.37.0 已包含虚拟表格 [#8316](https://github.com/emilk/egui/pull/8316) 修复，旧 egui_extras 补丁已停用；右到左布局问题 [#8343](https://github.com/emilk/egui/issues/8343) 仍开放。
- 当前处理：`apps/desktop/src/ui/mod.rs::configure` 仅在 debug 构建关闭 `warn_if_rect_changes_id`，因此该项诊断不能用于发现其他 ID 不稳定问题。
- 撤销条件：上游覆盖剩余误报后重新开启诊断，验证右到左布局、虚拟列表、侧栏动画，以及相邻行/帧的控件状态稳定性。

## Gemini 自定义网关兼容性

Rig 0.47.2 在普通和流式 Gemini 请求中使用 [`x-goog-api-key` 请求头](https://github.com/0xPlaygrounds/rig/pull/3111)，并[标记敏感头](https://github.com/0xPlaygrounds/rig/pull/3112)。自定义网关须支持该请求头。模型请求仅跟随同源重定向，协议、主机或端口变化时都应直接配置最终地址。回归测试使用本地模拟网关，第三方代理仍需按实际配置验证。

## AI 网关：连接失败与完整目录识别仍待验证

- 当前状态：Rig / rig-reqwest 0.47.2 已负责宽容解码、原始条目和签名回传；旧 SDK 签名解析问题已解决，不再保留旧版清洗/恢复方案。Torto 仍在 `plugins/llm/history.rs` 校验端点、凭据、模型和消息内容，HTTP 层保留完整 JSON 转流式桥接。
- 当前处理：`plugins/pdf_toc/agent.rs` 只对明确的 502/503/504 `provider_connection_failed` 最多重试两次，等待 1 秒、2 秒，计入总截止时间；成功前不执行工具。认证、限流、解析及普通 5xx 不走此策略。
- 待验证：在实际 Bifrost 端点完成《The psychology of reading》整本目录识别，检查选页、工具参数和停滞保护；SDK 解码回归通过不等于整本工作流完成。网关提前断连仍需上游连接日志，不能据 SDK 升级删除有限重试。
- 回归重点：签名多轮回传、真正 SSE、端点/凭据/模型切换、结构化结果校验，以及 `connection_retry_*` 的分类、同轮重发和有界失败。

## egui：程序定位被上一帧的边界回弹覆盖

- 当前状态：工作区的 egui 0.37.0 在应用程序设置滚动位置后，仍使用旧内容边界积分回弹和惯性。进入较长章节、从书架恢复位置时，新目标可能因此获得向上速度，导致聚焦块离开视窗；对应 [Torto #75](https://github.com/TortoTech/torto/issues/75)。
- 当前处理：程序定位只对指定轴取消旧惯性和旧 `scroll_to_*` 动画，跳过一次旧边界物理计算；随后仍按新内容边界钳制。普通用户滚动的惯性和回弹保留，维护说明见 [egui 补丁](../third_party/egui/PATCH.md)。
- 撤销条件：升级或移除补丁后，程序定位、内容增长、恢复阅读及上一章节末尾定位回归全部通过。本地原书检查使用 `TORTO_ISSUE75_BOOK` 运行 `issue75_local_algorithm_previous_chapter_and_shelf_resume_keep_focus_visible`，不调用 AI 或访问个人配置。

## 本地补丁维护入口

当前仍生效的依赖补丁以根目录 `[patch.crates-io]` 为准，具体维护和撤销条件见 [egui](../third_party/egui/PATCH.md)、[epaint](../third_party/epaint/PATCH.md)、[Markdown backend](../third_party/egui_commonmark_backend/PATCH.md)、[字体提供器](../third_party/egui_system_font_provider/PATCH.md)、[Vello](../third_party/vello-0.12.1/PATCH.md)、[Hayro](../third_party/hayro/TORTO_PATCHES.md) 和 [hayro-interpret](../third_party/hayro-interpret/TORTO_PATCHES.md)。不在本文重复保存补丁升级历史。
