简体中文 · [English](README.en.md)

# YouTube 插件（`community.youtube` · Protocol 2 / ABI 2）

面向 [Iris](https://github.com/Alpenl/iris)（`v0.0.41+`，插件接口 `0.0.2`；Iris v0.0.40 及更早请用 [v0.0.6](https://github.com/iris-plugins/iris-plugin-youtube/releases/tag/v0.0.6)）的**独立 Wasm 沙箱插件**，完全基于公开的 `iris-plugin-sdk` 构建，零主体代码侵入。

## 核心特性

1. **双后端多客户端容灾流解析**：
   - 默认走原生 **YouTube InnerTube 多客户端级联**（`ANDROID` 免 JS 签名直出 4K60 VP9/AV1 分轨流 → `IOS` 客户端与自适应 HLS → 已登录 `WEB` 客户端 → 仅在用户显式配置自定义 **Piped / Invidious** 实例时自动回退）。
   - 支持切换为优先使用公共或局域网自建的 **Piped / Invidious** 实例；配置内网地址（如 `http://192.168.1.x:3000`）时，自动接入 Iris 宿主的 `OriginLookup` + `RequestOrigin` 私网授权闭环（局域网地址自动直连不绕行代理）。
2. **最高 4K60 音画分轨与直播 HLS**：
   - 点播视频通过 `DirectHttp` 主视频流 + 多语言/原声 `Attachment` 独立高码率 Opus/AAC 音轨合成播放，并提供画质/编码切换菜单（`4K60` / `2K` / `1080P` / `720P` / `纯音频`）。
   - 直播间自动走 `hlsManifestUrl` 受控回环重写播放。
3. **六个来源与链接直达**：
   - 六个来源：`首页`（推荐流，搜索支持视频/直播/片单/频道类型筛选与游标翻页）、`趋势`、`直播`、`订阅`、`片单`（支持展开 `PL...` / 稍后观看 / 点赞片单及 `UC...` 频道目录）、`历史`。在 Iris 新侧栏（浏览页）里它们合成一个「YouTube」入口，进去后用一排标签切换；旧版侧栏里显示为「YouTube · 首页」等六项。
   - 链接直达：在 `首页` 的搜索框里直接粘贴视频链接、11 位视频 ID、`PL...` 片单号或 `@频道`，结果第一条就是它；也可按 `Ctrl+U` / `⌘U`（打开网络地址）粘贴 `youtube.com/watch?v=...`、`youtu.be/...`、`youtube.com/shorts/...`、`youtube.com/live/...` 直接起播。
   - 侧栏面板只放设置和账号，分「账号 / 播放 / 高级」三组；新侧栏里从 YouTube 页面包屑旁的齿轮进入。
   - 当前视频动作：右键菜单（新侧栏里是播放列表页标题下的按钮）提供「跳过赞助片段 开/关」和「重新加载字幕和章节」。
4. **播放增强全家桶（`media_enhance`）**：
   - **多语言字幕**：自动抓取 YouTube `json3` / XML / VTT 字幕并在沙箱内清洗转换为标准 UTF-8 WebVTT 临时产物挂载。
   - **视频章节 + Most Replayed 高能热力条**：同时解析视频简介时间戳章节、`/youtubei/v1/next` 官方章节面板与高频重播热力图曲线。
   - **SponsorBlock 跳过区间**：自动拉取并去重合并赞助商广告、片头、片尾、三连提醒等区间，渲染在进度条上供一键跳过。
5. **系统凭据库安全登录（`secrets`）**：
   - 支持直接粘贴浏览器 `Cookie`（含 `SAPISID` / `__Secure-3PAPISID`，插件内置纯 Rust SHA-1 动态计算 `SAPISIDHASH` 鉴权头）、Netscape `cookies.txt` 导出文本，或 OAuth `Bearer` 令牌；所有凭据均加密保存在 macOS Keychain / Windows 凭据管理器中。

## 安装方式

1. 前往本仓库 **Releases** 页面下载最新版的 `community.youtube.irisplugin`（并提供 `SHA256SUMS` 校验）。
2. 打开 **Iris → 设置 → 插件 → 安装插件包**，选择 `community.youtube.irisplugin` 并确认权限审查。
3. 若处于代理或透明网关（Surge / Clash TUN Fake-IP / NAT64）网络环境，Iris `v0.0.4+` 内核已自动跟随操作系统代理与虚拟网卡路由，零网络配置开箱即用。

## 本地开发与可重现打包

```bash
# 1. 运行完整单元测试与宿主契约校验
cargo test --locked

# 2. 编译 Wasm 并执行双次可重现校验打包
rustup target add wasm32-unknown-unknown
python3 -B package.py --locked --verify-reproducible --versioned-copy
```

构建产物输出至 `dist/community.youtube.irisplugin` 与 `dist/SHA256SUMS`。

## 参与维护

这个插件目前只有一位维护者，正在[招募共同维护者](https://github.com/iris-plugins/iris-plugin-youtube/issues/5)。修 bug、跟进上游接口变化、回答使用问题都欢迎，入门可以从带 [`good first issue`](https://github.com/iris-plugins/iris-plugin-youtube/labels/good%20first%20issue) 的 Issue 开始，贡献流程见 [贡献指南](https://github.com/iris-plugins/.github/blob/main/CONTRIBUTING.md)。

## 许可证

采用 `MIT OR Apache-2.0` 双重许可发布。
