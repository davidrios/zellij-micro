# uzellij

uzellij is a stripped-down fork of [Zellij](https://github.com/zellij-org/zellij), cut down to
what is needed to replace tmux: tiled panes and tabs in a terminal, with no plugins, no
floating panes and no GUI or web parts.

It installs as `uzellij` and keeps its own folders (`~/.config/uzellij`, `~/.cache/uzellij`,
`~/.local/share/uzellij`) and environment variables (`UZELLIJ_*`), so a normal Zellij install can
run next to it without sharing any state.

## What it keeps

- Tiled panes: split, focus, resize, move, close, fullscreen, rename.
- Tabs, drawn as a bar on the bottom row.
- Scrollback with search, and `EditScrollback` to open the scrollback in `$EDITOR`.
- Shell integration through OSC 133: jumping between prompts and copying the last command's
  output.
- Detach and attach, and several clients on one session.
- Session resurrection: quitting saves the tab and pane layout with each pane's working
  directory, and `uzellij attach <name>` brings it back with a plain shell in every pane.
  Commands that were running are not run again.
- Live reload of `config.kdl`, keybinding presets, themes and KDL layouts.
- Mouse support, Kitty and sixel graphics, and the clipboard.
- Linux, macOS and Windows.

## What it removes

Compared with Zellij: the WASM plugin system and all plugins (status bar, session manager and
so on), floating and stacked panes, swap layouts, the web server and web client, remote
attach, the `zellij terminal` GUI and desktop integration, nested sessions, attention
tracking and desktop notifications, pane mirrors, popups, the context menu, pane groups,
mouse hover effects, session suggestions and loading layouts from URLs.

Configuration options for removed features are ignored, so an existing Zellij config mostly
works after removing its bindings for removed actions.

## Building

```bash
cargo build --release
```

The binary is `target/release/uzellij`.

## Credit

Almost all of the code here is Zellij, written by Aram Drevekenin
([@imsnif](https://github.com/imsnif)) and the
[Zellij contributors](https://github.com/zellij-org/zellij/graphs/contributors). uzellij only
removes things. If you find it useful, please support the original project:

- GitHub Sponsors: <https://github.com/sponsors/imsnif>
- Ko-fi: <https://ko-fi.com/imsnif>
- Liberapay: <https://liberapay.com/imsnif>

Bugs that also happen in Zellij belong upstream at
<https://github.com/zellij-org/zellij>. Bugs that only happen in uzellij belong here.

## License

MIT, like Zellij. See [LICENSE.md](LICENSE.md).
