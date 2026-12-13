# Diskbloom

See where your disk space went. Explore the same folders in a **native terminal UI** or a **local browser**, with one Rust binary for Linux and macOS.

Hover over a ring to see a file or folder’s size and share of its parent. Click any visible folder, even several rings out, to jump straight to it. Click the center to go back up.

![Diskbloom in a browser: hovering over a project, jumping into a folder of renders and returning to the root](assets/zoom.gif)

## Run it

With [Homebrew](https://brew.sh/):

```sh
brew install theolundqvist/tap/diskbloom
```

Or build from source with a current [Rust toolchain](https://rustup.rs/):

```sh
cargo install --locked --git https://github.com/theolundqvist/diskbloom.git
```

```sh
diskbloom ~/Downloads             # terminal
diskbloom --web ~                 # open the printed URL in a browser
```

Omit the directory to scan the current folder. You can explore while the scan runs. To rescan, restart Diskbloom.

## In the terminal

![Native Diskbloom running in Kitty, inspecting a second-ring folder with its parent highlighted in the ranked list](assets/terminal.png)

Use the mouse or press `Tab` to move from the list onto the rings. Up and down travel around a ring; left and right move between levels. `Enter` opens the highlighted folder or shows a file’s details.

| Action | Terminal | Browser |
| --- | --- | --- |
| Select an entry | `↑` `↓` or `k` `j` | `↑` `↓` or `k` `j` |
| Go up from the list | `←` or `h` | `←` or `Backspace` |
| Back / forward | `[` `]` | Browser history |
| Show more / fewer rings | `+` `-` | `+` `-` |
| Search below this folder | `/` | `/` |
| Sort / reverse | `s` `r` | Sort menu and arrow |
| Inspect selection | `i` | `i` |
| Collect / review | `Space` `c` | `Space` `c` |
| Show controls | `?` | `?` |
| Quit | `q` | `Ctrl-C` in the serving terminal |

Direct Kitty and Ghostty sessions draw a pixel-resolution map. In tmux, Mosh and other text terminals, Diskbloom fits colored Unicode shapes to each cell. A taller pane gives the map more detail. Press `v` to switch between the split view, list and map. On narrow terminals the list takes priority.

## In the browser

<img src="assets/mobile.png" alt="Compact browser with a project open and a list of its largest folders" width="270" align="right">

The chart and ranked list stay linked. Follow a large slice, search recursively for a name, or tap a breadcrumb to return to an earlier folder. One to six rings are visible at once; you can keep opening folders beyond that.

**The collector is a review list, not a trash can.** Select a few paths to see their total. Adding a parent replaces its selected descendants so nothing counts twice. Copy paths from the browser, or use `y` for a path and `Y` for the whole list in terminals that allow OSC 52 clipboard requests. Diskbloom never moves or deletes your files.

### Exploring over SSH

On the remote machine, run `diskbloom --web --port 8080 .`. Forward that port from your own machine:

```sh
ssh -N -L 8080:127.0.0.1:8080 user@host
```

Open `http://127.0.0.1:8080/` locally. The server binds to IPv4 loopback only. It embeds all assets, with no external scripts, analytics or cloud account. Other processes on the same host can access scan metadata, including paths, while the server is running. Use it on trusted machines.

<br clear="right">

## Reading the numbers

- **Allocated space, not file length.** A sparse file can occupy much less than its reported length. A hard-linked file’s blocks count under the first name encountered. Sizes use decimal units.
- **A gap is not free space.** Very small entries may appear only in the list. The chart keeps their space in the parent instead of stretching the remaining wedges.
- **Folder totals and volume usage differ.** The scanner stays on the starting filesystem, does not follow symlinks inside the tree and reports read errors. The top bar covers the entire volume. A live filesystem can change during the scan.
- **Allocated does not mean reclaimable.** Other hard links, shared blocks and snapshots can keep space in use after a file is removed.

All screenshots and the demo use a synthetic directory tree scanned by Diskbloom.
