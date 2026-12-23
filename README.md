<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/sunbird-dark.svg">
  <img src=".github/assets/sunbird-light.svg" width="88" alt="">
</picture>

# Sunbird

A client modification and plugin platform for Discord Phoenix.

[sunbird.tools](https://sunbird.tools/) · [Discord](https://discord.gg/HuJbSbZctZ) · [Plugin API](crates/runtime/phoenix.d.ts) · [License](LICENSE)

</div>

Sunbird is a client modification for Discord Phoenix, Discord's native Rust client. If you know Vencord or BetterDiscord, it is the same idea for Phoenix: plugins, quality-of-life changes, custom UI, and themes, managed from settings inside the client. Bundled plugins are Rust compiled to WebAssembly, and you can also install JavaScript plugins, both sandboxed behind a typed plugin API.

Sunbird runs on Android, iOS, Windows, Linux, and macOS. No root or Xposed is needed, and on desktop the mod never patches Discord's files, so a Discord update does not undo it.

Phoenix is in early access, so today's installers also deal with its access gate and fast-changing builds. That is pre-release plumbing around the mod, not the point of Sunbird. Early access bugs and missing Phoenix features are not Sunbird bugs, and they are not worth reporting to Discord.

## Install

Open [sunbird.tools](https://sunbird.tools/) and pick your platform. The install method differs because Phoenix is packaged differently on each one:

- **Android (9+, arm64 and armv7):** the site builds a ready-to-install Sunbird APK in your browser, either as `com.discord` or side by side as `com.discord.phoenix`, with your catalog selections and an optional Frida gadget. To sign it with your own key instead, apply the Sunbird patch in [Morphe Manager](https://github.com/sunbird-tools/morphe-patches). On first launch, Sunbird downloads the selected plugins into app storage. Unfinished downloads retry on the next launch, and removed plugins stay removed across updates. Install custom plugins from a file in Sunbird settings.
- **iOS:** the site patches a decrypted Discord IPA in your browser, either one you select or the one it fetches from a third-party mirror and checks against a known SHA-256. Sideload the result with a tool such as AltStore or Sideloadly, open Discord, switch it to the new native client, and relaunch it.
- **Windows 10 or newer (x86-64 and arm64):** download the Sunbird launcher from the [latest GitHub release](https://github.com/sunbird-tools/sunbird/releases/latest), `sunbird-windows-x86_64.exe` or `sunbird-windows-aarch64.exe` on Arm, and run it once. It installs to `%LOCALAPPDATA%\Sunbird` and adds Sunbird shortcuts to the Start Menu and Desktop, plus a **Sunbird (access gate only)** shortcut that starts Discord without plugins. The launcher starts Discord with the mod loaded, updates itself on every launch, and checks that what it downloads is really a Sunbird launcher or loader, so a captive-portal page or a half-finished download is thrown away instead of installed. Downloads use Windows' own HTTP stack, so the system proxy and certificate store apply. SmartScreen may ask about the launcher, where "More info" then "Run anyway" starts it.
- **Linux (x86-64 and arm64):** run the command below. It lists Discord Phoenix builds with the one Sunbird supports first, checks the download's SHA-256, installs Discord into `~/.local/opt/discord-phoenix`, and adds **Sunbird** and **Sunbird (access gate only)** to your app menu. For terminal use, the installer prints the launcher path and adds `~/.local/bin/sunbird` if that name is available. Unpacking needs `brotli` or `node`. Run it again to switch builds.

  ```sh
  curl -fsSL https://assets.sunbird.tools/plugins/install-discord.sh | sh
  ```

- **macOS (Apple silicon and Intel):** quit Discord Phoenix and Sunbird, then run the same command in Terminal with `brotli` or `node` installed. Pick the recommended build and leave "Install Sunbird for it" selected. Discord Phoenix goes in `~/Applications/Discord Phoenix`, and Sunbird is a separate app that starts a re-signed copy of it with the mod loaded, keeps the copy and loader up to date, and leaves Discord's own app untouched. Open Sunbird from the path the installer prints. The copy may ask you to sign in once. If banners or Dock badges are missing, open **System Settings → Notifications**, select **Discord Phoenix** (or **Sunbird** if listed), and turn on **Allow Notifications** and **Badge application icon**.

  ```sh
  curl -fsSL https://assets.sunbird.tools/plugins/install-discord.sh | sh
  ```

If your Discord version is unsupported, the desktop installer warns you and offers the recommended version for your Sunbird channel. You can also keep the unsupported version or cancel.

After installing, open Discord through Sunbird and go to Settings → Sunbird. There you can toggle plugins, change their settings, install plugins from a URL or a file, edit their code, and open the JavaScript console. On desktop, `Ctrl+Shift+X` opens DevTools (`Cmd+Shift+X` on macOS).

Like other client mods, Sunbird hooks client internals, and Phoenix is moving quickly while it is in alpha. If a new Discord build misbehaves, turn plugins off. On Windows and Linux, **Sunbird (access gate only)** starts Phoenix without the runtime until Sunbird catches up. When a Discord update gets ahead of Sunbird, the next start lists the patches that failed and offers to install a newer Sunbird. If none has shipped yet, use the access gate only shortcut in the meantime.

Desktop launchers check for a newer loader before they start Discord, and plugin updates are handled in Settings. To remove Sunbird on Windows, run `%LOCALAPPDATA%\Sunbird\sunbird.exe --uninstall`. On Linux or macOS, end the install command with `sh -s -- --uninstall`. That removes Discord Phoenix's folder and keeps your login, then prints the command that removes Sunbird too:

```sh
curl -fsSL https://assets.sunbird.tools/plugins/sunbird-linux.sh | sh -s -- --uninstall
curl -fsSL https://assets.sunbird.tools/plugins/sunbird-macos.sh | sh -s -- --uninstall
```

On mobile, remove the Sunbird app as you would any other app.

## Plugins

Plugins are how Sunbird changes Discord. Bundled plugins are Rust compiled to WebAssembly against `sunbird-sdk`, and custom plugins can also be JavaScript bundles that Sunbird runs in QuickJS with a typed `phoenix` object. A plugin can watch or change events as Discord handles them, add UI inside Discord, keep its own settings and data, and, only with permission, talk to Discord or the web.

Manage plugins in Settings → Sunbird. You can turn a plugin on or off, open its page to change settings and see what it can reach, edit its code, apply updates, or uninstall it. The catalog installs bundled plugins from [assets.sunbird.tools](https://assets.sunbird.tools/). You can also install a plugin from a local `.js` or `.wasm` file, or an HTTPS link to one, including a GitHub file or a gist (gists support JavaScript plugins only). TypeScript sources need to be bundled to JavaScript first.

The bundled plugins live in [`plugins/`](plugins/). CI packs the Rust plugins into WebAssembly with `plugin-pack` ([`web/tools/bundle-plugins.ts`](web/tools/bundle-plugins.ts) drives the build) and publishes them to the same site, so installed copies can update in place.

<details>
<summary>Bundled plugins</summary>

**Messages and media**

| Plugin | What it does |
|---|---|
| [`bigger-stream-preview`](plugins/bigger-stream-preview) | Opens the preview of someone's stream full size from the menu on them (Desktop) |
| [`clear-urls`](plugins/clear-urls) | Removes tracking parameters from links you send and receive |
| [`clip-upload`](plugins/clip-upload) | Sends an MP4 of up to 25 MiB as a Discord clip with `/clip`, opening a file picker when run (Desktop) |
| [`dearrow`](plugins/dearrow) | Replaces YouTube titles and thumbnails in embeds using DeArrow |
| [`fakenitro`](https://github.com/sunbird-tools/plugins/tree/main/fakenitro) | Sends custom and animated emojis as links, and renders fake emojis, stickers, and GIFs as real ones |
| [`fix-embeds`](plugins/fix-embeds) | Rewrites X/Twitter, Instagram, TikTok, and custom links for working embeds |
| [`keyword-notify`](https://github.com/sunbird-tools/plugins/tree/main/keyword-notify) | Notifies you when someone says one of your keywords or regexes in the servers you pick |
| [`message-latency`](plugins/message-latency) | Marks messages that took long to send with a clock in their header |
| [`message-logger`](https://github.com/sunbird-tools/plugins/tree/main/message-logger) | Keeps deleted messages and edit history |
| [`no-reply-mention`](plugins/no-reply-mention) | Stops your replies from pinging the person you reply to |
| [`preview-message`](plugins/preview-message) | Adds a button by the message box that shows how the message you are typing will look, as your other plugins would send it, without sending it |
| [`quick-delete`](plugins/quick-delete) | Adds a message action that deletes your message without asking to confirm |
| [`send-timestamps`](plugins/send-timestamps) | Turns a time you send in backticks into a Discord timestamp |
| [`silent-message-toggle`](plugins/silent-message-toggle) | Sends messages without notifying anyone, always or when they start with a prefix |
| [`silent-typing`](plugins/silent-typing) | Prevents Discord from sending typing indicators |
| [`spoiler-mode`](plugins/spoiler-mode) | Adds a toggle to automatically spoiler everything you send |
| [`text-replace`](plugins/text-replace) | Rewrites your outgoing messages by find and replace rules |
| [`translate`](plugins/translate) | Translates messages from the message menu, or every message in selected channels, using Kagi or Google |
| [`unsuppress-embeds`](plugins/unsuppress-embeds) | Suppresses or unsuppresses embeds on messages from the message menu |
| [`view-raw`](plugins/view-raw) | Opens a message's raw text and JSON in a viewer |

**People and servers**

| Plugin | What it does |
|---|---|
| [`global-badges`](plugins/global-badges) | Shows user badges from other Discord client mods on profiles |
| [`member-count`](plugins/member-count) | Shows how many members a server has, and how many are online, in its tooltip in the server list (Desktop) |
| [`permissions-viewer`](https://github.com/sunbird-tools/plugins/tree/main/permissions-viewer) | Shows someone's roles and permissions on a server and in a channel |
| [`platform-indicators`](https://github.com/sunbird-tools/plugins/tree/main/platform-indicators) | Shows which devices people are online from: desktop, mobile, web or console |
| [`questify`](plugins/questify) | Notifies you of new and finished quests, and hides the ones you don't want |
| [`read-all`](plugins/read-all) | Adds a button under Home in the server list that marks every server as read (Desktop) |
| [`reviewdb`](https://github.com/sunbird-tools/plugins/tree/main/reviewdb) | Adds a ReviewDB tab to user profiles |
| [`server-list-indicators`](plugins/server-list-indicators) | Shows online friend and server counts under Home in the desktop server list |
| [`session-notifier`](plugins/session-notifier) | Notifies you when your account signs in on a new device |
| [`shortcut-screenshare`](plugins/shortcut-screenshare) | Starts, stops and switches a screen share of a display, a camera or the window in front from global shortcuts (Windows x86-64) |
| [`show-timeout-duration`](plugins/show-timeout-duration) | Shows remaining timeout duration beside usernames |
| [`view-icons`](plugins/view-icons) | Lets you copy and save avatars opened in the media viewer (Desktop) |
| [`voice-indicator`](plugins/voice-indicator) | Shows a speaker icon next to the name of anyone in a voice channel you can see |
| [`voice-message-button`](plugins/voice-message-button) | Puts Record Voice Message in the chat bar on Windows and Linux, where Discord keeps it in the + menu |

**Interface**

| Plugin | What it does |
|---|---|
| [`always-expand-roles`](plugins/always-expand-roles) | Always expands the role list in profile popouts (Desktop) |
| [`better-folders`](plugins/better-folders) | Shows open folders in a sidebar, opens or closes them as you switch servers, and offers plain or custom folder icons (Desktop) |
| [`character-counter`](plugins/character-counter) | Always shows the message box's character count as used/limit (Desktop) |
| [`client-theme`](plugins/client-theme) | Tints all of Discord with a color you pick (Desktop) |
| [`collapse-channels`](plugins/collapse-channels) | Collapses the channel list to the server rail and brings it back, from a header button or a shortcut |
| [`ctrl-enter-send`](plugins/ctrl-enter-send) | Enter starts a new line and Ctrl+Enter sends (Desktop) |
| [`custom-idle`](plugins/custom-idle) | Sets how long Discord waits without input before setting you idle, or never (Windows) |
| [`desktop-themes`](plugins/desktop-themes) | Live `.theme.css` themes on Desktop Phoenix |
| [`double-click-voice-channel`](plugins/double-click-voice-channel) | Requires double-clicking a voice channel to join it instead of a single click |
| [`fake-profile-themes`](plugins/fake-profile-themes) | Shows profile theme colors encoded in invisible 3y3 text in a bio |
| [`game-activity-toggle`](plugins/game-activity-toggle) | Adds a game activity button next to Mute button (Desktop) |
| [`gif-paste`](plugins/gif-paste) | Puts a GIF chosen in the picker into the message box instead of sending it (Desktop) |
| [`hide-composer-buttons`](plugins/hide-composer-buttons) | Hides extra buttons in the message bar (Gift, Voice Message, etc.) |
| [`horizontal-server-list`](plugins/horizontal-server-list) | Shows the server list in a row across the top or bottom of the window (Desktop) |
| [`ignore-calls`](plugins/ignore-calls) | Silences incoming calls from people or DMs you pick, or every call (in a group call, one ignored person silences the ring for the whole call) |
| [`image-zoom`](plugins/image-zoom) | Magnifies the picture under the pointer while you hold the left button on it in the media viewer, with the wheel changing zoom and Shift plus the wheel the lens size (Windows and Linux x86-64) |
| [`middle-click-autoscroll`](plugins/middle-click-autoscroll) | Middle click to scroll toward the pointer, as in browsers (Desktop) |
| [`no-accidental-calls`](plugins/no-accidental-calls) | Hides the call buttons at the top of a DM, so a stray tap can't ring someone |
| [`no-ads`](plugins/no-ads) | Hides Nitro, Shop and Quests in the DM list and the Gift button in the message box |
| [`no-animations`](plugins/no-animations) | Turns off various Discord animations (Desktop) |
| [`no-blocked-messages`](plugins/no-blocked-messages) | Hides messages from blocked (and optionally ignored) users completely |
| [`no-f1`](plugins/no-f1) | Stops F1 from opening Discord's help page (Desktop) |
| [`no-haptics`](plugins/no-haptics) | Disables haptic feedback and vibration across the app |
| [`no-pending-count`](plugins/no-pending-count) | Hides the badge counts of incoming friend requests and message requests (Desktop) |
| [`no-telemetry`](plugins/no-telemetry) | Blocks Discord's analytics events and client metrics |
| [`no-profile-themes`](plugins/no-profile-themes) | Strips profile themes, effects, avatar decorations, and name styles |
| [`custom-sounds`](plugins/custom-sounds) | Silences or replaces individual Discord sounds (Desktop) |
| [`notification-volume`](plugins/notification-volume) | Plays notification, call and other app sounds quieter (Desktop) |
| [`scroll-speed-fix`](plugins/scroll-speed-fix) | Fixes slow mouse wheel scrolling in messages and DMs when Discord is zoomed in (Linux desktop) |
| [`taptap`](plugins/taptap) | Double-tap a message to reply, or your own to edit |

</details>

## Writing a plugin

A plugin is either one JavaScript file or a Rust crate compiled to WebAssembly.

- **JavaScript** needs no toolchain: write a `.js` file, install it from Sunbird Settings, and change it in place. Sunbird runs it in QuickJS with a typed `phoenix` object. Start here for a plugin you keep for yourself or share as a file or link.
- **Rust** is how the bundled plugins in this repository are written. It builds against `sunbird-sdk`, and its grants are checked when it compiles. Plugins submitted to this repository must be Rust; see [Rust plugins](#rust-plugins) below.

### Your first JavaScript plugin

**1. Write it.** The plugin below adds a word count under long messages. It has two settings, and it changes the message only in this client; nothing extra is sent to Discord. Save it as `word-count.js`.

```ts
// @description Adds a word count below long messages
// @version 1.0.0
// @author you
// @permissions gateway

const settings = phoenix.settings.define({
  minWords: {
    type: "number",
    title: "Minimum words",
    description: "Only mark messages with at least this many words",
    default: 80,
  },
  includeBots: {
    type: "switch",
    title: "Include bots",
    default: false,
  },
});

phoenix.hook(phoenix.gateway.messageCreate, {
  before(message) {
    if (!settings.includeBots && message.author.bot) return;

    const words = message.content.trim().split(/\s+/).filter(Boolean).length;
    const minimum = Math.max(1, Math.round(settings.minWords));
    if (words < minimum) return;

    message.content += `\n-# ${words} words`;
  },
});
```

The settings appear on the plugin's page in Sunbird Settings. Read them where you use them, as above, because each property returns the user's current choice. Use `phoenix.on(...)` when a plugin only needs to observe an event after Phoenix handles it; use `phoenix.hook(...)` when it needs to change the payload in `before`, drop it by returning `false`, or run in `after` with the result Phoenix saw.

**2. Install it.** On desktop, open Settings → Sunbird → Plugins and press **+ File** to pick `word-count.js`, or **+ URL** for an HTTPS link to one (a GitHub file or a gist works too). On a phone, paste the link into the install field on the plugins page. The plugin starts right away, and its page lists its settings and what it can reach.

**3. Change it.** The plugin's page has **Edit Code**, which opens its source in an editor; **Save & Reload** runs the new version at once. Press Ctrl+Shift+X (Cmd+Shift+X on macOS) for Sunbird DevTools: its Console shows what `phoenix.log` writes and your plugin's errors, and the prompt at the bottom runs JavaScript in the same runtime, so a call like `Object.keys(phoenix)` or `phoenix.commands.list()` can be tried before it goes in a plugin. The prompt runs with your Discord session, like the plugin does.

**4. Get types.** Download [`crates/runtime/phoenix.d.ts`](crates/runtime/phoenix.d.ts) next to your file and add two lines under the header, so an editor such as VS Code checks every `phoenix` call as you type:

```js
// @description Adds a word count below long messages
// @permissions gateway
// @ts-check
/// <reference path="./phoenix.d.ts" />
```

Sunbird reads the header up to the first line that is not a comment, so the two extra lines change nothing at run time. A plugin written in TypeScript has to be bundled into one `.js` file first, with the `// @` lines kept at the top, for example `esbuild word-count.ts --bundle --format=iife --banner:js="// @description ..." --outfile=word-count.js`.

### A slash command and a shortcut

Commands and shortcuts need no permission. This plugin adds `/flip`, which sends Heads or Tails, and Alt+C, which only shows the result to you:

```js
// @description Flips a coin with /flip or Alt+C
// @version 1.0.0
// @author you

const flip = () => (Math.random() < 0.5 ? "Heads" : "Tails");

phoenix.commands.register({
  name: "flip",
  description: "Flips a coin and sends the result",
  execute() {
    return flip();
  },
});

// Desktop only, so check that the client has it.
phoenix.ui.addShortcut?.({
  key: "c",
  alt: true,
  run() {
    phoenix.ui.toast(flip());
  },
});
```

`execute` sends what it returns in place of the command, or nothing when it returns nothing; `ctx.reply(text)` answers only the user. Both registrations go away when the plugin is turned off, so nothing has to be undone by hand.

### Plugin files

An installed plugin is one `.js` or `.wasm` file. Sunbird takes its name from the file name, or from the folder for entry files such as `index.js`. A JavaScript plugin's `// @` lines at the top give its description, version, author, and permissions; a WebAssembly plugin carries the same metadata inside. The example above has no TypeScript-only syntax, so it can be saved as `word-count.js` and installed from a file as written. Other header lines can start a plugin turned off (`// @enabled false`) or name the oldest Sunbird it needs (`// @min-sunbird ...`). `// @min-discord 2026-12-09` names the oldest Discord build, by the UTC day its source was committed, which desktop reads from Discord's own release string whatever its version number looks like. On an older Discord the plugin stays unloaded and its updates wait; phones have no such day yet, so there it always loads.

An optional `platform` limits which clients can enable a plugin. Use `mobile` (Android and iOS), `desktop` (Windows, Linux and macOS), or an OS name such as `android`, `ios`, `windows`, `linux` or `macos`. An OS can include a CPU family (`linux-x86` or `linux-arm`) or a specific architecture (`linux-x86_64`, `linux-arm64`, `android-armv7` or `android-i686`). `aarch64` is an alias for `arm64`. The architecture is the one the client process runs on.

Both TypeScript manifests and Rust plugin attributes accept a single target (`platform: "mobile"`) or alternatives (`platform: ["android", "linux-x86_64"]`). For a JavaScript bundle, write `// @platform android,linux-x86_64`. Omitting the field keeps the plugin available on every platform. Clients outside the declared targets show **Unsupported**.

### The API at a glance

[`crates/runtime/phoenix.d.ts`](crates/runtime/phoenix.d.ts) is the full reference. Most plugins only need a small part of it:

| API | Use it for |
|---|---|
| `phoenix.gateway`, `phoenix.on`, `phoenix.hook` | Watching or changing gateway events as Phoenix handles them. |
| `phoenix.ui` | Buttons, message accessories and actions, decorations, server tooltips, profile content, dialogs, pages, notifications, clipboard, and toasts. |
| `phoenix.commands` | Slash commands in the message box. |
| `phoenix.messages` | Local-only messages and interceptors for text you send. |
| `phoenix.settings`, `phoenix.storage`, `phoenix.log` | Settings controls, per-plugin JSON storage, and log lines. |
| `phoenix.stores` | Read-only SQL over Phoenix's local cache. |
| `phoenix.discord` | Discord API calls in your session, plus request and response interceptors. |
| `phoenix.fetch` | HTTP requests to other hosts. |
| `phoenix.bridge` | Android host modules by number, for low-level work. |
| `phoenix.themes` | `.theme.css` and `.theme.json` themes on Desktop Phoenix and phones, when the current build supports them. |

### Permissions

Declare only what a plugin uses. Settings, storage, logging, commands, and high-level UI need no permission. Everything else is left out of the plugin's `phoenix` object or refused until it is declared in `// @permissions` (or `permissions` in `manifest.ts`):

- `gateway`: gateway events, and the message cache through `stores`
- `discord`: Discord API requests made as you, and request and response interceptors
- `http`: `fetch` to any host, and images and links from any host
- `files`: writing new files where the user says, through `files` (desktop)
- `messages`: reading and rewriting message and composer text through `messages`
- `gateway-send`: changing or dropping the gateway frames the client sends, like presence and voice state, through `gateway.onSend`
- `global-shortcuts`: shortcuts pressed in any app through `ui.addGlobalShortcut`, and recording one with `ui.recordShortcut` while the plugin's settings page is open (Windows only)
- `hooks`: host modules through `bridge` and the raw view tree. It includes the permissions above except `files` and `global-shortcuts`.

Each plugin page in Settings lists what the plugin can reach. An update that asks for more than the copy you have is refused until you remove the plugin and install it again.

A few notes from the type file are worth knowing before you start:

- Some members are optional or only exist on one kind of client. They are marked with `?` in `phoenix.d.ts`, so check for them before calling them.
- Use a setting with `type: "secret"` for API keys and tokens. It is shown masked and kept out of the plugin's log lines.
- A replacement gateway payload is turned back into JSON, so numbers above 2^53 lose precision. Discord IDs in the typed payloads are strings.
- Hooks and settings are removed when a plugin is turned off, reloaded, or uninstalled. If a plugin starts anything else, undo it in `phoenix.onUnload(...)` or with the remover a registration returned.
- QuickJS is not a browser. Do not assume DOM or web globals such as `URLSearchParams` exist.

### Rust plugins

The plugins in this repository are Rust crates in the [`plugins/`](plugins/) workspace, each compiled to a WebAssembly component against [`sunbird-sdk`](crates/sdk). The SDK is a plugin's one dependency: it re-exports the `wit-bindgen` bindings for the `sunbird:plugin` interface in [`wit/`](wit/), so a plugin's component imports exactly the grants it declares. A plugin is one `impl Plugin` behind `#[sunbird_sdk::plugin(..)]`. The attribute carries the manifest (`description`, `version`, `author`, and the optional `platform`, `enabled`, `warning`, `unlisted`, `restart`, `min_sunbird` and `min_discord`) plus `grants`, `tags` (the enum its handlers receive) and `settings` (a `#[derive(Settings)]` struct that becomes the plugin's settings page). Only the handlers the `impl` defines are exported.

```rust
use std::cell::RefCell;

use sunbird::plugin::{
   entities::Message,
   types::Icon,
   ui::{Action, Choice, MessageAction, add_message_action, insert_composer},
};

thread_local! {
   static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
}

struct CopyId;

#[sunbird_sdk::plugin(
   description: "Adds a message action that quotes the message's id",
   version: "0.1.0",
   author: "you",
)]
impl Plugin for CopyId {
   async fn init() -> Result<(), String> {
      let action = add_message_action(0, &MessageAction {
         row: Choice {
            label: "Copy id to chat".to_owned(),
            icon: Some(Icon::Mana("Id".to_owned())),
            danger: false,
         },
         priority: 0,
         conditional: false,
         children: Vec::new(),
      })
      .map_err(|err| err.name())?;
      ACTION.set(Some(action));
      Ok(())
   }

   async fn message_action(_tag: u32, _child: Option<u32>, message: &Message) {
      if let Some(id) = message.id() {
         let _ = insert_composer(&format!("message {id}"));
      }
   }
}
```

Start from [`plugins/example`](plugins/example/src/lib.rs) for a tour of the API (settings, UI, gateway rewrites and slash commands), or read a small one like [`quick-delete`](plugins/quick-delete/src/lib.rs). Good ones to read next are [`silent-typing`](plugins/silent-typing/src/lib.rs) for a request interceptor, [`message-latency`](plugins/message-latency/src/lib.rs) for settings with a gateway hook, [`hide-composer-buttons`](plugins/hide-composer-buttons/src/lib.rs) for settings that add and remove UI as they change, and [`view-raw`](plugins/view-raw/src/lib.rs) for a message action that opens a page. Settings are a struct deriving `sunbird_sdk::Settings`, with `#[setting(key = "..", title = "..", description = "..", default = ..)]` on each field; `bool` fields are switches, `String` fields text, `f64` fields numbers, and a `#[derive(Choice)]` enum a select. `storage::get` and `storage::set` keep per-plugin JSON, and `log::write` writes to the Console in Sunbird Settings.

A new plugin is a `plugins/<name>/` crate with a `Cargo.toml` and `src/lib.rs`, added to the members of [`plugins/Cargo.toml`](plugins/Cargo.toml). Run `node web/tools/bundle-plugins.ts --out <dir> my-plugin` to build one plugin for testing; it needs the nightly toolchain that `plugins/rust-toolchain.toml` pins and `wasm-opt` from Binaryen (install it separately or set `WASM_OPT` to its path). On Windows, with the local debug shell enabled for the target client, `.\scripts\dev.ps1 -HotReload my-plugin` bundles it and reloads it through that shell. Leave that shell off outside development, because it can run code with your Discord session. For tests, `nu scripts/test-plugins.nu --linux <discord-phoenix> my_plugin` runs a plugin's `crates/plugin-harness` scenarios against a Discord build; see [CONTRIBUTING.md](CONTRIBUTING.md).

Rust plugins declare `grants` instead of `// @permissions`: `gateway` for gateway events and the message cache, `rewrite` to change or drop them, `discord_read` and `discord_write` for Discord API calls as you, `http` for `fetch`-style requests to other hosts, `messages` for outgoing message text, `native` for loading native libraries (which asks the user first), `gateway_send` for the frames the client sends, and `global_shortcuts` for shortcuts pressed in any app. Each grant adds the matching `with-*` world from [`wit/worlds.wit`](wit/worlds.wit), and a handler that needs a grant the plugin did not declare fails to compile.

With `grants: [files]`, Rust plugins can [save new files](wit/files.wit) on Windows, macOS and Linux (Zenity or KDialog). `files::save_as("chat.html".into()).await?` shows Save As and returns `None` on cancel. For related files, `files::new_folder()?` creates a fresh directory under Sunbird's `exports`. Use `folder.create("chat.html")?` for each file and `folder.show().await?` to reveal the folder. Both flows support `file.write(chunk).await?` and `file.name()` for relative links. Plugins cannot read files or overwrite existing names. Android and iOS return `not-on-this-platform`.

The repository's bundler also builds a JavaScript plugin from TypeScript: `plugins/<name>/src/index.ts` with a `manifest.ts` exporting a `Phoenix.Manifest`, which it turns into the same `// @` header lines.

## How it works

- **Loader:** [`crates/loader`](crates/loader) builds the native library that starts Sunbird inside Discord: `libplm.so` in the Android APK through a renamed `DT_NEEDED`, a dylib in the iOS app, `phoenix.dll` loaded into the suspended Discord process by the Windows launcher, `libphoenix.so` through `LD_PRELOAD` on Linux, and `libphoenix.dylib` through `DYLD_INSERT_LIBRARIES` in the signed macOS copy.
- **Runtime:** [`crates/runtime`](crates/runtime) starts QuickJS, gives each plugin its permission-scoped `phoenix` object, and evaluates the bundled and installed plugin files. The mobile and desktop runtime crates provide the platform settings, UI, and transport pieces behind that API.
- **Hooks:** gateway events are hooked by walking Phoenix's event registry by name and swapping handler pointers. On mobile, Sunbird works through Phoenix's UI-op bridge, with [sunhook](https://github.com/sunbird-tools/sunhook) inline hooks on Android and vtable swaps on iOS. On desktop it hooks GPUI builders, `libdiscord/crates/http` vtables, and native settings directly.
- **Pre-release builds:** Phoenix is currently gated and changes often. Sunbird finds the gate and its other targets from strings and code shape rather than fixed offsets, patches the gate in current builds, and ships no-plugin desktop fallbacks for builds it has not caught up with yet.
- **Signing:** Android builds are signed with the key in [`crates/patcher/keys/`](crates/patcher/keys/) using APK Signature Scheme v3, so updates install over each other and you stay signed in.
- **Updates:** CI publishes loaders and plugin bundles to assets.sunbird.tools with their checksums. Desktop launchers fetch the current loader before launch, and Settings applies plugin updates in place.

## Building from source

Most people only need the site above. To build Sunbird itself, start with the layout, then the command for your platform.

<details>
<summary>Repository layout</summary>

| Path | What |
|---|---|
| `crates/loader` | The library Discord loads (`libplm.so`, `phoenix.dll`, `libphoenix.so`, `libphoenix.dylib`). |
| `crates/runtime` | The shared QuickJS plugin runtime and the `phoenix` API. |
| `crates/runtime-mobile` | Android and iOS: the UI-op bridge, Settings pages, and UI patches. |
| `crates/runtime-desktop` | Desktop: GPUI hooks, HTTP transport hooks, Sunbird pages in User Settings, and the tray. |
| `crates/inject` | The Windows launcher (`sunbird-windows-x86_64.exe` and `sunbird-windows-aarch64.exe`). |
| `crates/hook`, `crates/sigs`, `crates/sigscan` | Native hooking, build-independent binary locators, and the `sigscan` CLI. |
| `crates/ui-mobile`, `crates/wire` | Mobile UI-op and bridge frame codecs. |
| `crates/ui-desktop` | Desktop host primitives: clipboard, URLs, notifications, tray, and GPUI surface hooks. |
| `crates/patcher`, `crates/patcher-web` | The APK and IPA patcher CLI, and its wasm build for the site. |
| `crates/stand-in*` | A fake gateway library for testing hooks without Discord. |
| `docs/` | Phoenix schema generated from the documented mobile build. |
| `plugins/` | Bundled Rust plugins, compiled to WebAssembly. |
| `crates/sdk`, `crates/plugin-pack` | `sunbird-sdk`, the one dependency a wasm plugin needs, and `plugin-pack`, which builds the plugins into components. |
| `wit/` | The `sunbird:plugin` WIT interface; each grant is an import a plugin opts into. |
| `scripts/` | Desktop installers and dev build helpers. |
| `web/` | Assets CI deploys to assets.sunbird.tools. |
| `frida/` | Frida gadget bootstrap. |

</details>

<details>
<summary>Build commands</summary>

On Linux and Apple silicon macOS, `nix build` builds the patcher CLI by default.
Use `nix run .#patcher` or `nix run .#sigscan` to run either CLI.
`nix build .#patcher-web` puts the browser patcher in `result/pkg/`.
`nix build .#plugins` puts the public plugin bundles and their index in `result/plugins/`.

- **Android (Linux with Nix):**

  ```sh
  nix develop
  nu scripts/phoenix.nu base.apk config.arm64_v8a.apk config.xxhdpi.apk config.en.apk
  ```

  Pass `config.armeabi_v7a.apk` instead of the arm64 split for a 32-bit phone. This builds the loader and the patcher, bundles the plugins, patches the splits, and installs them with `adb`.

- **Android (Windows):** `.\scripts\dev.ps1` (needs `cargo-ndk`, the Android SDK and NDK, and a JDK).
- **Windows desktop:** `.\scripts\dev.ps1 -Desktop` for the dev loop, or `cargo build --release -p phoenix-loader -p phoenix-inject` for `phoenix.dll` and the launcher. CI lints and tests the desktop crates on `windows-latest` (x86-64, MSVC) on every pull request, and builds both binaries with `-C target-feature=+crt-static`.
- **Linux desktop:** `cargo build --release -p phoenix-loader` (`target/release/libphoenix.so`).
- **macOS desktop:** `cargo build --release -p phoenix-loader` (`target/release/libphoenix.dylib`).
- **iOS:** built on macOS with Xcode for `aarch64-apple-ios` (see [`nix/darwin-checks.nix`](nix/darwin-checks.nix)).
- **Plugins and site assets:** `node web/tools/bundle-plugins.ts` and `nu scripts/site.nu web`.

The site itself lives in [sunbird-tools/site](https://github.com/sunbird-tools/site).

</details>

## Help and contributing

Questions and bug reports are welcome in [Discord](https://discord.gg/HuJbSbZctZ) and [GitHub Issues](https://github.com/sunbird-tools/sunbird/issues). For a bug report, include your platform, the Sunbird version shown in Settings, the plugin involved if there is one, and what you did before it happened. Logs help, but remove tokens, message content, and anything private first.

If you are changing code, read [CONTRIBUTING.md](CONTRIBUTING.md) for how changes are reviewed, and [AGENTS.md](AGENTS.md) before touching code. AGENTS.md is the detailed map of the crates, build and debug workflows, signing and privacy rules, and code style. For Phoenix internals, start with the generated schema in [`docs/phoenix-356207.md`](docs/phoenix-356207.md) before decompiling anything again.

## Contributors

<a href="https://github.com/sunbird-tools/sunbird/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=sunbird-tools/sunbird" alt="Contributors" />
</a>

<sub>Licensed under [EUPL-1.2](LICENSE). Not affiliated with Discord.</sub>
