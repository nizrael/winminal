<img src="assets/icon.png" width="96" alt="">

# Winminal

A light SSH client for Windows in pure Rust. The main idea: files and folders
are copied between Explorer and a server with the ordinary clipboard, right
from the terminal. When that isn't enough, a file manager with two panels takes
the place of the terminal.

[Download the latest version](https://github.com/nizrael/winminal/releases/latest)

![A session on a server, with its load below the terminal](docs/terminal.png)

![The file manager in place of the terminal: this computer on the left, the server on the right](docs/files.png)

| Start page | Light theme |
|---|---|
| ![Saved connections and shells of this computer](docs/connections.png) | ![The same session in the light theme](docs/light.png) |

## Installation

Download `winminal.exe` from
[Releases](https://github.com/nizrael/winminal/releases/latest) and run it,
there is nothing to install. The program isn't signed with a Windows
certificate, so SmartScreen may warn at the first start: "More info" → "Run anyway".

The program tells you about new versions (the check can be turned off) and
installs them only when you ask. The digital signature of every update is checked.

## Features

**Files**
- Copy files and folders in Explorer and paste them into the folder open in the terminal, and the other way round.
  Progress is shown below the terminal and can be cancelled; existing files are replaced only after a question.
- A file manager with two panels, like Midnight Commander or Total Commander: the switch below the icon of a session,
  or `Ctrl+Shift+F`. It begins in the folder of the terminal. Each panel shows this computer or the server.
- Copying, moving, renaming, deleting, owner and rights, with the usual keys, the right mouse button, the clipboard
  (also between two servers) or by dragging to the other panel. Files can be dragged in from Explorer.
- A viewer for files up to 100 MB (logs, other encodings, even binary files). It needs little more memory than the file itself.
- A text editor with colors for common formats, search and replace. Line ends, owner and rights of a file stay as they are,
  and it warns if someone else has changed the file meanwhile. For files up to 20 MB, and as light as the viewer.
- Encodings are recognized: UTF-8, UTF-16, Windows-1251, CP866, KOI8-R and many others. The encoding below the text opens a menu
  to read the file in another one or to save it in another one. A character that the encoding doesn't have is never lost silently.
- Where your rights on the server aren't enough you are asked for your `sudo` password, and only that step is done as root.
  The password isn't kept; the rights are given up after 15 minutes without use, or with a click on "root".

**Connections**
- Saved connections, search, quick connect: host and port first, then user and password.
- Login by password, key (OpenSSH, `.ppk`), OpenSSH certificate, SSH agent
  (OpenSSH, Pageant) and keyboard-interactive.
- The server's key is checked, with a warning if it has changed.
- Saved passwords are encrypted by Windows (DPAPI) for the current user and only work for the server they were saved for.
- Optional master password (Settings; Argon2id and AES-256-GCM), if you like together with the TPM of the computer.
  It is asked for after each start and after a time without use, when a saved password is needed.
  It can't be recovered: whoever forgets it can only delete the saved passwords.
- Import of connections from PuTTY (with forwarded ports) and WinSCP, without passwords: Settings → Import.
- Optional compression of the traffic, on by default for connections that show windows of Linux programs.

**Port forwarding**
- A port of this computer to the server's side (`ssh -L`), a port of the server to this computer (`-R`),
  and a SOCKS proxy (`-D`, versions 4, 4a and 5). Set up in the connection: Edit → Ports.
- Changes apply to open sessions right away. The strip below the terminal shows the ports, with details on hover.
- Only the computer with the port can use it, unless you write `*:8080` instead of `8080`.
- A port that is taken is tried again every 10 seconds. All ports close together with the session.

**Sessions**
- Icons on the left, any number of sessions in one window.
- Open sessions are remembered and listed again after an update or a restart, to be connected with one click.
- PowerShell (every installed version), Command Prompt and WSL of this computer, next to the servers.
  "Admin" opens PowerShell or Command Prompt with administrator rights, in a separate window.
- A strip below the terminal: CPU, GPU, memory and disks of the server (Linux), details on hover.
  NVIDIA, AMD and Intel cards are shown if the server reports their load. Only the open session is polled.

**Windows of Linux programs (X11)**
- They open on your computer, nothing has to be installed: the X server is built in and runs only when needed.
  An X server of your own can be used instead. Programs that need OpenGL don't work with the built-in one.
- They close together with their session.

**Looks**
- Three themes for the whole window: dark, classic (PuTTY) and light.
- The desktop shows through the window, blurred on Windows 11, from 0 to 100%, title bar included.
- The window is redrawn only when something changes, so an idle program doesn't use the CPU.

What isn't done or checked yet is listed in [PLAN.md](PLAN.md).

## Keys and mouse

| Action | How |
|---|---|
| Paste files into the current folder of the server | `Ctrl+Shift+V` or the menu |
| Paste text | `Ctrl+Shift+V`, right click |
| Copy the selected name or path as a file | `Ctrl+Shift+C` |
| Copy text | select with the mouse, or `Ctrl+Insert` |
| Menu | `Shift` + right click; just right click if the clipboard holds files |
| Files instead of the terminal, and back | `Ctrl+Shift+F` |
| Close a session | the cross on its icon, or middle click |
| Scroll the history | wheel, `Shift+PageUp` / `Shift+PageDown` |

In the file manager:

| Action | How |
|---|---|
| Open a folder, edit a file | `Enter` or double click; files of this computer open in their Windows program |
| Folder above, other panel | `Backspace`, `Tab` |
| Rename, view, edit, copy, move, new folder, delete | `F2`, `F3`, `F4`, `F5`, `F6`, `F7`, `F8` |
| New file, owner and rights, look again | `Shift+F4`, `Ctrl+P`, `Ctrl+R` |
| Select | `Shift` or `Ctrl` with a click, `Shift` with the arrows, `Insert`, `Ctrl+A` |
| Clipboard | `Ctrl+C`, `Ctrl+X`, `Ctrl+V`; the path only: `Ctrl+Shift+C` |
| Find a name | type its first letters |
| Drag to move, not copy | hold `Shift` |

In the editor: `Ctrl+S` or `F2` saves, `Ctrl+F` finds, `Ctrl+Z` and `Ctrl+Y` undo and redo, `Tab` and `Shift+Tab` move the selected lines, `Esc` or `F10` closes. The viewer (`F3`) changes nothing: the arrows,
`PgUp`, `PgDn`, `Home` and `End` scroll, `F4` goes on to editing, `F3` or `Esc` closes.

In a local session files are pasted as their paths.

A file from the server is downloaded at the moment you paste it in Explorer.

## Firefox from Ubuntu

Firefox installed as a snap doesn't find the X11 key by itself and says
`cannot open display`. Add this to `~/.bashrc` on the server:

```
[ -n "$SSH_CONNECTION" ] && [ -n "$DISPLAY" ] && export DISABLE_WAYLAND=1 XAUTHORITY="${XAUTHORITY:-$HOME/.Xauthority}"
```

## Where the data is

`%APPDATA%\Winminal`: `winminal.json` (connections and settings), `sessions.json` (open sessions, without passwords) and `known_hosts`.

## Building and testing

The program is built on Linux. You need Rust with the `x86_64-pc-windows-gnullvm`
target and [llvm-mingw](https://github.com/mstorsjo/llvm-mingw) unpacked in `~/.local/opt`.

```
scripts/build-windows.sh            # dist/winminal.exe
scripts/test.sh                     # all tests, needs Docker
scripts/test.sh --screen /tmp/shots # also takes screenshots of the window
```

## Code

| File | What it does |
|---|---|
| `src/ssh.rs` | connection, login, X11, current folder on the server |
| `src/forward.rs` | port forwarding and the SOCKS proxy |
| `src/files.rs` | files and folders of this computer and of servers: listing, copying, deleting |
| `src/server.rs` | access to files over SFTP, as oneself and through `sudo` |
| `src/panels.rs` | the file manager |
| `src/viewer.rs`, `src/editor.rs` | the viewer and the text editor |
| `src/encoding.rs` | encodings of text files |
| `src/page.rs`, `src/text.rs`, `src/syntax.rs` | what both show: only the visible rows, and their colors |
| `src/edit.rs`, `src/find.rs`, `src/search.rs` | changing and undoing, search and replace |
| `src/clip.rs` | clipboard, files for Explorer |
| `src/session.rs` | background work of one session |
| `src/local.rs` | PowerShell and other shells of this computer |
| `src/view.rs` | drawing the terminal, keys and mouse |
| `src/app.rs` | window, list of sessions, dialogs, settings |
| `src/look.rs` | looks: colors, glass, icons, buttons |
| `src/stats.rs` | load of the server: polling and parsing |
| `src/load.rs` | the strip with the load of the server and the forwarded ports |
| `src/xserver.rs` | starting the built-in X server |
| `src/title.rs` | the title bar |
| `src/dpi.rs` | moving the window between screens with different scaling |
| `src/import.rs` | reading connections of PuTTY and WinSCP |
| `src/update.rs` | checking for and installing new versions |
| `src/master.rs`, `src/app/master.rs` | the master password: encryption and dialogs |
| `src/tpm.rs` | keys in the TPM |
| `src/store.rs` | storing connections, passwords and open sessions |

The icon is made from `assets/icon.png` by `scripts/make-icon.py`.

## Releasing

Raise `version` in `Cargo.toml`, commit, and run
`scripts/release.sh <file with release notes>`. It needs a logged-in `gh` and the
signing key (`~/.config/winminal-release/key.pem`), which is not in the repository.

## License

[MIT](LICENSE)

The `.exe` contains a separate program, the X server
[VcXsrv](https://github.com/marchaesen/vcxsrv), under GPL-3.0, see
[third_party/xserver](third_party/xserver/README.md).
