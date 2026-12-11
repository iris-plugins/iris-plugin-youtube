[简体中文](README.md) · English

# YouTube Plugin (`community.youtube` · Protocol 2 / ABI 2)

A standalone **Wasm sandbox plugin** for [Iris](https://github.com/Alpenl/iris) (`v0.0.27+`, Plugin API `0.0.1`; recommended with the two-page `Playlist / Browse` sidebar in `v0.0.29+`), built solely on the public `iris-plugin-sdk` with zero changes to Iris core.

## Features

1. **Dual-Backend Multi-Client Stream Resolution**:
   - Uses native **YouTube InnerTube multi-client fallback** by default (`ANDROID` for direct 4K60 VP9/AV1 adaptive streams without JS signature deciphering → `IOS` + adaptive HLS → signed-in `WEB` → automatic fallback to a user-configured **Piped / Invidious** instance only when explicitly configured).
   - Supports prioritizing public or self-hosted LAN **Piped / Invidious** instances; LAN addresses (e.g. `http://192.168.1.x:3000`) use Iris's `OriginLookup` + `RequestOrigin` private-network approval flow and bypass system proxies automatically.
2. **Up to 4K60 Adaptive Audio/Video & Live HLS**:
   - VOD streams combine a `DirectHttp` video stream with multi-language/original `Attachment` Opus/AAC audio tracks and expose a quality/codec switcher (`4K60` / `2K` / `1080P` / `720P` / `Audio Only`).
   - Live streams play through controlled loopback `hlsManifestUrl` rewriting.
3. **Six Sources & Direct URL Playback**:
   - Six sources: `Home` (recommendations + search with video/live/playlist/channel filters and cursor pagination), `Trending`, `Live`, `Subscriptions`, `Playlists` (expands `PL...`, Watch Later, Liked Videos, and `UC...` channels), and `History`. In Iris's two-page sidebar (`Browse`), they fold into a single **YouTube** entry with top tabs; in older Iris versions they appear as six `YouTube · ...` sources.
   - Direct open: paste a video URL, 11-char video ID, `PL...` playlist ID, or `@channel` directly into the `Home` search bar, or press `Ctrl+U` / `⌘U` (`Open URL`) with `youtube.com/watch?v=...`, `youtu.be/...`, `youtube.com/shorts/...`, or `youtube.com/live/...`.
   - The sidebar panel holds only account and settings (`Account / Playback / Advanced`), accessible from the gear icon next to the YouTube breadcrumb in the two-page sidebar.
   - Current-video actions (context menu and below the title on the `Playlist` page): **Toggle SponsorBlock** and **Reload Subtitles & Chapters**.
4. **Playback Enhancements (`media_enhance`)**:
   - **Multi-language subtitles**: fetches YouTube `json3` / XML / VTT captions and converts them inside the sandbox to UTF-8 WebVTT artifacts.
   - **Chapters & Most Replayed heat map**: parses description timestamps, `/youtubei/v1/next` official chapters, and the replay heat curve.
   - **SponsorBlock skip segments**: fetches and merges sponsor/intro/outro/interaction segments onto the timeline for one-click skipping.
5. **System Keychain / Credential Manager Sign-In (`secrets`)**:
   - Supports browser `Cookie` (`SAPISID` / `__Secure-3PAPISID`, with pure-Rust SHA-1 `SAPISIDHASH` signing), Netscape `cookies.txt`, or OAuth `Bearer` tokens, stored encrypted in macOS Keychain or Windows Credential Manager.

## Permissions

| Permission | Purpose |
| --- | --- |
| `read_state` | Read current playback state to sync subtitle, chapter, and SponsorBlock enhancements. |
| `media_source` | Provide the six YouTube browse sources, search, playlist expansion, and stream resolution. |
| `url_resolver` | Handle direct YouTube URLs opened via `Ctrl+U` / `⌘U`. |
| `media_enhance` | Attach cleaned WebVTT subtitles, chapters, heat map, and SponsorBlock skip markers. |
| `secrets` | Store sign-in cookies or OAuth tokens in the OS credential vault. |
| `notifications` | Show toast/OSD feedback for sign-in, backend fallback, and action status. |
| `ui_sidebar` | Render the Account / Playback / Advanced settings panel. |
| `ui_status` | Display current playback/plugin status badges. |
| `ui_modal` | Show sign-in, backend configuration, and direct-open dialogs. |
| `net_http` | Query YouTube InnerTube, SponsorBlock (`sponsor.ajay.app`), and optional Piped/Invidious instances. |

## Installation

1. Open **Iris → Settings → Plugins → Discover → Manual Install → GitHub Repo…** and enter `iris-plugins/iris-plugin-youtube`, **or** download the latest `community.youtube.irisplugin` (with `SHA256SUMS`) from **Releases** and install via **Install Plugin Package**.
2. Review and confirm the requested permissions.
3. Under proxy or transparent-gateway environments (Surge / Clash TUN / NAT64), Iris automatically follows OS proxy and routing rules with zero extra plugin network setup.

## Compatibility & Verified Platforms

- **Iris version**: Protocol 2 / ABI 2, Plugin API `0.0.1` (`Iris v0.0.27+`; best with the two-page sidebar in `v0.0.29+`).
- **Verified platforms**: Unit tests and reproducible `wasm32-unknown-unknown` builds verified on macOS, Windows, and Linux CI (`ubuntu-24.04`). Live streaming behavior depends on YouTube's upstream endpoints and regional network access.

## Local Development & Reproducible Packaging

```bash
# 1. Run unit tests and manifest contract checks
python3 -B package.py --manifest-only-check
cargo test --locked

# 2. Build Wasm and verify reproducible double-build packaging
rustup target add wasm32-unknown-unknown
python3 -B package.py --locked --verify-reproducible --versioned-copy
```

Build outputs are written to `dist/community.youtube.irisplugin` and `dist/SHA256SUMS`.

## Contributing

This plugin is currently maintained by a single maintainer and is [looking for co-maintainers](https://github.com/iris-plugins/iris-plugin-youtube/issues/5). Bug fixes, upstream API maintenance, and user support are all welcome. See [`good first issue`](https://github.com/iris-plugins/iris-plugin-youtube/labels/good%20first%20issue) and the [Contributing Guide](https://github.com/iris-plugins/.github/blob/main/CONTRIBUTING.md).

## License

Dual-licensed under `MIT OR Apache-2.0`.
