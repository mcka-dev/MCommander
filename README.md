<div align="center">

<img src="res/mcommander-256.png" width="96" alt="MCommander icon">

# MCommander

**A fast, keyboard-driven dual-pane file manager for Windows, written in Rust.**

Total Commander's workflow and key layout, rebuilt from scratch, with light and dark themes.

![Rust](https://img.shields.io/badge/Rust-2024-B7410E?logo=rust&logoColor=white)
![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?logo=windows&logoColor=white)
![egui](https://img.shields.io/badge/UI-egui%200.38-2E7FD8)
![License](https://img.shields.io/badge/license-MIT-466A4A)

</div>

![MCommander in the light theme](docs/images/main-light.png)

![MCommander in the dark theme, with the quick view panel](docs/images/main-dark.png)

## Why MCommander?

If your hands already know <kbd>F5</kbd> copy, <kbd>F6</kbd> move, <kbd>Tab</kbd> and <kbd>Num +</kbd>, MCommander will feel at home on the first keystroke. It reads your existing Total Commander `wincmd.ini` on first start, so your directory hotlist, command-line history, panel paths, sort order, quick-search style and saved FTP connections come along.

- **Two panels with folder tabs**: full, brief and thumbnail views (Explorer's previews of photos, videos and documents), sortable and resizable columns, history, hotlist and drive buttons. Click a folder in the path line above a panel to jump there, or click beside it to type or paste a path: a folder, a file, a folder inside an archive or an `sftp://` / `ftp://` URL.
- **Separate folder trees**, as in Total Commander: one tree for the active panel or one beside each panel (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F8</kbd> or **Show > Separate Tree**). A tree opens itself down to its panel's folder, a click shows a folder in the panel, and <kbd>Shift</kbd>+<kbd>Tab</kbd> puts the keyboard in it: arrows to move and open/close branches, letters to search, and F5/F6/F7/F8, <kbd>Shift</kbd>+<kbd>F6</kbd>, <kbd>Alt</kbd>+<kbd>Enter</kbd>, the context menu and the clipboard act on the folder. Drop files on a tree folder to copy them there; a closed folder opens when you hold them over it.
- **The Total Commander keyboard layout**: F-keys, Num +/-/\*, Ctrl+Alt quick search (or letter-only, as in TC), Ctrl+Left/Right, Ctrl+U and the rest. Press <kbd>F1</kbd> in the app for the full list.
- **The Total Commander mouse**: right-click to mark or unmark a file or folder. Right-drag applies the same mark to a range. Hold the right button still to open the context menu for the selection, including the item under the pointer. Explorer-style selection with the left button is an option.
- **Background file operations**: copy, move, delete (recycle bin or permanent) and rename on the fly with masks such as `*.bak`. They show progress, speed, cancel and an overwrite dialog (overwrite / skip / older / auto-rename, each with an "all" variant).
- **Protected local folders**. If Windows denies access when opening a folder, choose **As Administrator** to request a one-time listing through UAC. The reader returns names and metadata to the panel, then exits. Folder permissions stay unchanged. Cancelling or receiving another denial leaves the current folder open. A manual refresh can request permission again.
- **Administrator retry** for local files and folders. If Windows denies a folder creation, copy, move, rename, delete, archive save or extraction, review the action and paths and choose **As Administrator** to retry through Windows Shell. MCommander keeps its original privileges. When packing or unpacking to a protected folder, allow enough temporary space for the finished archive or the extracted files that need elevation. Extraction groups all protected files and nested folders into one request per archive. F5 and clipboard paste also group denied copies in the destination folder. Pasting into the source folder creates a numbered copy, such as `report(1).zip`. **Esc** cancels the job. Items already processed are not rolled back. This retry does not grant access to unreadable input files, network shares or server operations.
- **Archives open like folders**: ZIP, 7z, RAR and tar (plain, .gz, .xz, .bz2, .zst). Browse with Enter, copy files out, unpack (Alt+F9) and test. You can also pack (Alt+F5) to ZIP, 7z or tar.gz/xz/bz2. ZIP archives can additionally be edited in place: copy files in, delete inside. Everything runs in-process with exact Unicode names, without needing 7-Zip.
- **FTP, FTPS and SFTP**: <kbd>Ctrl</kbd>+<kbd>F</kbd> opens your saved connections, <kbd>Ctrl</kbd>+<kbd>N</kbd> connects to a host or URL such as `sftp://me@nas/home/me`, and <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd> disconnects. A server shows up in a panel like a folder: copy and move in both directions (whole folder trees, with progress and the overwrite dialog), rename, create folders, delete, view (F3) and edit (F4; the file is uploaded again when you save it). Transfers use their own connection, so you can keep browsing. Passwords are kept in the Windows Credential Manager. SFTP host keys are checked against `known_hosts` (MCommander's own and `~/.ssh/known_hosts`), and FTPS certificates against the Windows certificate store, and you are asked before an unknown key or a self-signed certificate is trusted. SFTP logs in with your `~/.ssh` keys, a key file or a password. FTP supports passive and active mode, MLSD and Unix/Windows listings, and servers with DOS-style paths such as `SD0:\logs`.
- **Lister (F3)**: text with encoding detection, wrap and search, plus hex for any size and an image view. In Hex, drag in either column to select the same bytes in both. In Text and Hex, the context menu offers Ctrl+C to copy text and Ctrl+Shift+C to copy the original bytes as hexadecimal values. Each Hex copy accepts up to 32 MiB of selected bytes. N/P step to the next or previous file. In Options → Programs, choose the internal Lister or an external viewer as the F3 default. Alt+F3 uses the other viewer.
- **Find files (Alt+F7)**. Jump to a result or send the list to a panel. Closing the window hides it, so <kbd>Alt</kbd>+<kbd>F7</kbd> brings back the last search.
  - **General** supports masks with exclusions, filename regular expressions, multiple folders separated by semicolons and searches within marked files and folders. Choose the current folder, 1–10 subdirectory levels or all levels. Find text by literal or regular expression, match whole words or exclude files containing the text.
  - **Advanced** filters by modification date, file size and read-only status. Bounds are inclusive and either end can be blank. The date buttons fill in fixed calendar dates. Text and size filters return files only.
  - **Load/Save** stores named filters, including enabled search text, in plain text in the INI file. The starting folder and panel selection are excluded.
  - **'Everything'** searches names as you type with [Everything](https://www.voidtools.com/) and its command-line client `es.exe` (1.1.0.35 or newer, in PATH or next to `mcommander.exe`). Use Everything's own search syntax. An empty "Search in" means everywhere.
- **Multi-Rename Tool (Ctrl+M)**: `[N]`, `[E]`, `[C]`, `[P]` and date placeholders, search and replace with regex, case conversion and a live preview.
- **Synchronize directories**: recursive compare by size and date, with a direction you can change per file and a one-click sync.
- **Button bars you can change**: the bar under the menu and the vertical bar between the panels use Total Commander's `.bar` format, so your TC bars come along, sub-bars included. A button can run internal commands (`cm_Copy`, also several in a row), `cd` to a folder, start a program with TC's parameters (`%P%N`, `%S`, `%T`, list files with `%L`, `?` to edit them first), or open another bar as a menu. Right-click a button to change or delete it, drop files on a button to open them with its program, and drop a program on an empty spot to add it. MCommander draws its own pictures for TC's icon library and shows the real icons of programs.
- **Windows integration**: Explorer's own context menu (right-click beside the files, on **[..]** or on the path line for the folder's menu with **New**), shell icons, property sheets, file clipboard compatible with Explorer, and drag & drop between panels, from Explorer, and out to Explorer and other apps. Folders refresh automatically when they change, and network shares and removable drives are read in the background, so a slow share never freezes the window.
- **Light, dark or follow Windows**, including a dark title bar, switchable at runtime.

<table>
<tr>
<td><img src="docs/images/multi-rename.png" alt="Multi-Rename Tool"></td>
<td><img src="docs/images/sync.png" alt="Synchronize directories"></td>
</tr>
</table>

## Getting started

### Download

Grab `MCommander-<version>-win-x64.zip` from the [latest release](https://github.com/Mad-Mange/MCommander/releases/latest), unzip it and run `MCommander.exe`. It is a single self-contained file for Windows 10/11 x64, with nothing to install. The binary is not code-signed, so SmartScreen may ask once.

### Build from source

#### Requirements

- Windows 10 or 11 (x64)
- [Rust](https://rustup.rs/) stable with the MSVC toolchain
- The Windows SDK (for `rc.exe`, which embeds the icon and manifest); it comes with Visual Studio Build Tools

#### Build and run

```powershell
git clone https://github.com/Mad-Mange/MCommander.git
cd MCommander
cargo build --release
.\target\release\mcommander.exe
```

The release build is a single self-contained `mcommander.exe`; copy it anywhere you like.

### Command line

| Option | Meaning |
|---|---|
| `mcommander.exe [left] [right]` | Open the given directories in the left and right panels |
| `/L=path`, `/R=path` | Same, Total Commander style |
| `/I=file.ini` | Use another settings file |
| `--size=WxH` | Initial window size |
| `--keys=...` | Scripted input for UI tests (see below) |

## Keyboard essentials

| Key | Action | Key | Action |
|---|---|---|---|
| <kbd>F3</kbd> | View | <kbd>Tab</kbd> | Switch panel |
| <kbd>F4</kbd> | Edit | <kbd>Insert</kbd> / <kbd>Space</kbd> | Select (Space counts directory size) |
| <kbd>F5</kbd> | Copy | <kbd>Num +</kbd> / <kbd>Num -</kbd> / <kbd>Num \*</kbd> | Select group / unselect / invert |
| <kbd>F6</kbd> | Move / rename | <kbd>Ctrl</kbd>+<kbd>D</kbd> | Directory hotlist |
| <kbd>Shift</kbd>+<kbd>F6</kbd> | Rename in place | <kbd>Alt</kbd>+<kbd>F7</kbd> | Find files |
| <kbd>F7</kbd> | New folder | <kbd>Ctrl</kbd>+<kbd>M</kbd> | Multi-Rename Tool |
| <kbd>F8</kbd> / <kbd>Del</kbd> | Delete. Use <kbd>Shift</kbd>+<kbd>Del</kbd>, <kbd>Shift</kbd>+<kbd>F8</kbd> or hold Shift when confirming **Yes** to bypass the recycle bin. | <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> | New tab / close tab |
| <kbd>Alt</kbd>+<kbd>F5</kbd> / <kbd>Alt</kbd>+<kbd>F9</kbd> | Pack / unpack | <kbd>Ctrl</kbd>+<kbd>Q</kbd> | Quick view panel |
| <kbd>Ctrl</kbd>+<kbd>F1</kbd> / <kbd>F2</kbd> | Brief / full view | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F1</kbd> | Thumbnails view |
| <kbd>Alt</kbd>+<kbd>F1</kbd> / <kbd>F2</kbd> | Choose drive | <kbd>Ctrl</kbd>+<kbd>U</kbd> | Swap panels |
| <kbd>Alt</kbd>+<kbd>F10</kbd> | Directory tree | <kbd>Ctrl</kbd>+<kbd>B</kbd> | Branch view (all subfolder files) |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F8</kbd> | Separate tree: one, two, none | <kbd>Shift</kbd>+<kbd>Tab</kbd> | Between the file list and its separate tree |
| <kbd>Alt</kbd> / <kbd>F10</kbd> | Focus the menu bar. <kbd>F9</kbd> opens the Files menu. | <kbd>Shift</kbd>+<kbd>F10</kbd> | Explorer context menu |
| <kbd>Alt</kbd>+<kbd>Left</kbd> / <kbd>Right</kbd> | Back / forward | <kbd>Ctrl</kbd>+<kbd>C</kbd> / <kbd>X</kbd> / <kbd>V</kbd> | File clipboard (works with Explorer) |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | Connect to a saved FTP/SFTP server | <kbd>Ctrl</kbd>+<kbd>N</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd> | New connection by URL / disconnect |

Typing goes to the command line at the bottom (`cd`, `md`, `rd` and drive changes run internally; anything else starts in the current folder; launchers of Windows programs such as VS Code's `code .` start without a console window), unless you choose a letter-only quick search mode in the options, as in Total Commander.

Use <kbd>Shift</kbd>+<kbd>Right</kbd> to focus the command line in any file view. <kbd>Up</kbd> or <kbd>Down</kbd> returns to the file list and preserves the draft.

When the active panel shows a server, **Disconnect** appears below the main toolbar and closes that connection. The toolbar's **Connect to FTP/SFTP server** button still opens the connection list so you can connect to another server.

Click the **left arrow** in a panel header to browse Explorer locations in that panel. Your name opens your Windows profile. Home, Gallery (where available), This PC, Libraries, Network, Control Panel and Recycle Bin all use the panel's own file list and history. Use **Alt+Left** to return. The **right arrow** (**Alt+Down**) shows the current tab's directory history. Double-click the empty space after the path and file mask, click the star, or press **Ctrl+D** to open the directory hotlist. Choose **Configure...** to edit the selected entry's title or folder path, add entries, or change their order.

Right-click a row (hold the right button in right-button selection mode) or press **Menu** or **Shift+F10** for its Windows context menu. A click on a marked row targets the whole selection. When Windows has no common menu, MCommander offers actions that work for the whole selection. **Enter** or double-click opens folders in the panel and launches individual Control Panel applets such as **Region** in their own system dialogs.

In **Recycle Bin**, hover over a name to check the original path. Select one or more files or folders and choose **Restore** to return them to their original locations or **Delete** to permanently remove them. Windows handles confirmations and name conflicts. Right-clicking empty space only offers **Refresh**.

Click beside the path in a panel header and press **Enter** after typing a path or a mask. Use `~` for your Windows profile, `~\Downloads` for a subfolder, or `..\release\*.exe` to navigate and filter in one step. Click the mask itself to replace just that part. A mask such as `?a.*` or `*.txt;*.md | draft*` filters files in the current tab and keeps folders visible. Use `*.*` or **Ctrl+F10** to show all files again.

Right-click a folder tab to duplicate, rename, lock, copy or close it. Use <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> to duplicate a tab in the background or <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> to list all tabs in the current panel. Closing other tabs or duplicates keeps locked tabs open.

**Ctrl+S** opens quick search with filtering on. The active panel shows matching files and folders along with `..`. A file mask set in the header or via **Show > Custom...** (**Ctrl+F12**) still applies. Selected files hidden by quick search keep their selection and are excluded from file operations until visible again.

- Press **Ctrl+S** again or click the funnel to toggle filtering. MCommander remembers this choice for normal quick search under **Configuration > Options > Quick search > Hide non-matching files and folders**.
- Use **Up/Down** to move through matches and **Insert** to select. **Backspace** widens the filter, **Ctrl+W** deletes the last word and **Ctrl+Y** or **Ctrl+Z** clears the text.
- **Esc** closes the box and leaves a funnel in the status line. Press **Esc** again, **F2**, **Ctrl+R** or **Ctrl+F10**, or change folders to clear the filter. **Ctrl+Shift+S** restores the last filter.

Names match from the beginning by default. Start with `*` to match anywhere. Both `*` and `?` work as wildcards. A dot acts like `*.`, so `win.i` also finds `wincmd.ini`. By default, a character that would leave no matches is ignored. MCommander imports `QuickSearchMatchBeginning`, `QuickSearchExactMatch`, `QuickSearchAutoFilter` and `QuickSearchAllowNoMatch` from Total Commander.

## Settings

Settings live in `%APPDATA%\MCommander\mcommander.ini`. On the very first start MCommander looks for Total Commander's `wincmd.ini` (in `%COMMANDER_INI%`, `%APPDATA%\GHISLER` or the TC folder) and imports the parts that map one-to-one, plus the connections in `wcx_ftp.ini` (without passwords, which TC only scrambles). You can import again at any time with **Configuration > Import Total Commander Settings**, or **Import from TC** in the connection dialog. MCommander never writes to Total Commander's files. MCommander centers its main window in the monitor's work area on first start and fits its own saved window placement to the current monitor layout on later starts.

Saved FTP/SFTP connections are part of `mcommander.ini`; their passwords are stored in the Windows Credential Manager (as `MCommander:ftp://user@host`). Trusted SSH host keys and accepted FTPS certificates are kept next to the settings in `known_hosts` and `trusted_certs`.

If MCommander ever crashes, the cause is appended to `%TEMP%\mcommander-panic.log`; please include it when you report the problem.

**Configuration > Options** covers the theme (light, dark or follow Windows), font size, which window parts are visible, the separate trees (and whether the panel follows the tree's cursor), quick search style, mouse selection mode, recycle bin, delete confirmation, and the editor and terminal commands.

The button bars are kept next to the settings as `default.bar` (under the menu) and `vertical.bar` (between the panels), in Total Commander's format. Until you change a bar, MCommander uses its built-in one. **Configuration > Button Bar...** and **Vertical Button Bar...** open the editor, as does a right-click on a bar. The import copies Total Commander's bars and fills in `%COMMANDER_PATH%`; buttons with commands MCommander doesn't have are shown greyed out.

## How it is built

MCommander is about 21,000 lines of Rust (tests included) in one binary crate:

| Module | Responsibility |
|---|---|
| `app.rs`, `commands.rs` | Application state, input routing and the command dispatcher (the equivalent of TC's `cm_*` commands) |
| `ui.rs`, `dialogs.rs`, `paint_icons.rs`, `theme.rs` | Custom-drawn panels with egui, modal dialogs, vector toolbar icons and the light/dark palettes |
| `panel.rs`, `vfs.rs` | Tabs, cursor, selection and history; local, archive, server and search-result locations; sorting |
| `archive.rs` | ZIP (read/write), 7z, tar.* (read/create) and RAR (read) behind one entry iterator |
| `ops/` | Copy/move/delete/pack jobs on worker threads (`CopyFileExW` with progress and cancel), uploads, downloads and server-side operations |
| `remote/`, `remote_ui.rs` | FTP/FTPS (suppaftp + rustls) and SFTP (russh) behind one blocking interface; host key and certificate trust, saved connections, Credential Manager, the connect dialogs |
| `viewer.rs`, `search.rs`, `rename.rs`, `sync.rs`, `tree.rs` | Lister, Find Files, Multi-Rename, Synchronize, CD tree |
| `septree.rs` | Separate folder trees: lazy (and for slow drives background) reading, following the panels, keyboard and drag & drop |
| `win.rs`, `icons.rs`, `watch.rs` | Win32: drives, shell execution, recycle bin, clipboard, context menu, icons, keyboard hook, change notifications |
| `buttonbar.rs`, `bar_ui.rs`, `params.rs` | Button bars in TC's `.bar` format, their editor, and the `%P%N` parameter placeholders |
| `config.rs`, `ini.rs` | Settings and the `wincmd.ini` import |

The file lists are drawn row by row on egui's painter, so only visible rows cost anything. A directory with 5,000 files scrolls smoothly, and the app uses no CPU while idle.

## Testing

Add or update an automated regression test for every bug fix or change to user-visible behavior. Run the file-panel UI tests with `cargo test --locked ui::tests::`.

```powershell
cargo test                                         # unit and integration tests (real temp folders, archives and local FTP/FTPS/SFTP servers)
powershell -File scripts\make_screenshots.ps1      # regenerates the screenshots above via scripted UI input
cargo run --example test_servers                   # local FTP (2121), FTPS (2122) and SFTP (2222, demo/demo) servers to try the client
cargo build --example fake_es                       # stand-in for Everything's es.exe: copy it as es.exe to a folder in PATH to try Find Files without Everything
```

The app accepts `--keys=` scripts for end-to-end UI checks. The steps are comma separated: key names such as `F5`, `Ctrl+F3` or `Alt+Shift+F9`, plus `Text:abc`, `Click:x;y`, `NumPlus`, `CtrlV`, `Wait:300`, `Shot:file.png` (main window), `ShotChild:file.png` (Lister), `ShotSearch:file.png` and `Exit`.

## Not (yet) included

Coming from Total Commander, you will miss plugins (WCX/WFX/WLX/WDX), custom columns, user-defined `em_` commands, a configurable Start menu, multi-file property sheets, and updating 7z/tar archives in place (they are read-only; only ZIP can be modified). RAR archives can be read but not created. The FTP client has no proxy/firewall settings, direct server-to-server transfers (FXP) or resuming of interrupted transfers yet, and SFTP does not use Pageant or the SSH agent. Pull requests are welcome.

## About this project

MCommander is an independent, clean-room reimplementation. Its behaviour follows Total Commander's public documentation and keyboard reference; no Total Commander code, binaries, icons or artwork are included or derived. The icons are drawn by the app itself.

*Total Commander* is a trademark of Christian Ghisler / Ghisler Software GmbH. MCommander is not affiliated with or endorsed by Ghisler Software. If you like this way of working, consider [buying Total Commander](https://www.ghisler.com/).

## License

[MIT](LICENSE)
