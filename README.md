# Claude Usage Meter

A small always-on-top meter for your Claude plan limits. It shows one bar for each limit your plan has: the 5-hour **Session** limit, the **Weekly** limit and, on Max plans, the per-model weekly limits.

- **Windows tray:** one icon with both numbers: **Session % on top, Weekly % on the bottom**, each half green, amber or red. Hover over it for reset times; click it to show or hide the meter window. Windows hides new tray icons behind the **^** arrow at first: click the **^**, then drag the icon onto the taskbar next to the clock.
- **Mac menu bar:** a ring plus your numbers as text, for example "S 60%  W 59%". Click it to show or hide the meter window.
- **Meter pill:** starts as a slim pill (**● S 74% | ● W 60%**) in the bottom-right corner, just above the clock, and stays on top of other windows, so your numbers always show even if Windows hides the tray icon. Drag it anywhere; it remembers where you put it. Double-click it to expand to the full card, and double-click the card (or press **–**) to shrink it back. **×** hides it; click the tray icon to bring it back.
- **Bar colors:** green under 70%, amber from 70%, red from 90%.
- **Tick mark:** shows how far you are through the current window. If the bar is past the tick, you're using the limit faster than time is passing ("ahead of pace").
- **Weekly breakdown:** under the Weekly bar, a line shows how much of the weekly limit each product used (for example "Cowork 45% · Chats 9% · Claude Code 4%").
- **Alerts:** one notification at 80% and one at 95% per limit, and another when that limit resets.
- Right-click the tray icon for **Refresh now**, **Start at login** and **Quit**. The meter refreshes every 2 minutes.

## Before you install

The meter reads the sign-in that **Claude Code** stores on your computer, so you need:

1. A Claude Pro or Max plan.
2. Claude Code installed and signed in. In a terminal, run `claude` and type `/login` once.

Claude Code's sign-in expires every few hours and Claude Code renews it while it runs. When Claude Code isn't running, the meter renews it the same way and saves it back, so Claude Code stays signed in too. If the sign-in can't be renewed, the meter tells you to run `claude` and type `/login` again.

> The meter uses the same private usage data Claude's own apps use. It isn't an official API, so a Claude update could break the meter until it's fixed. When that happens the meter says "Can't read usage right now" rather than showing wrong numbers. Your sign-in never leaves your computer except to ask Anthropic for your usage.

## Install on Mac

1. Download `Claude Usage Meter_x.y.z_universal.dmg` and open it.
2. Drag **Claude Usage Meter** into **Applications**.
3. The app isn't signed by Apple, so the first time: open **Applications**, **right-click** the app, choose **Open**, then click **Open** again.
   - On newer macOS versions, if there is no Open button: try to open the app once, then go to **System Settings → Privacy & Security**, scroll down, and click **Open Anyway**.
4. macOS asks whether the app can use the "Claude Code-credentials" item in your keychain. Enter your Mac password and click **Always Allow**.
5. Look for the ring in the menu bar, next to the clock.

## Install on Windows

1. Download `Claude Usage Meter_x.y.z_x64-setup.exe` and run it.
2. If Windows shows "Windows protected your PC", click **More info** → **Run anyway**. (The app isn't code-signed.)
3. Look for the ring in the system tray. If you don't see it, click the **^** arrow next to the clock and drag it out.

## Building

Releases are built by GitHub Actions (`.github/workflows/release.yml`): push a tag like `v0.1.0`, or run the workflow from the Actions tab. It produces the Windows installer and a universal Mac `.dmg` on a draft release.

To build locally you need Rust and the Tauri CLI (`cargo install tauri-cli --version "^2" --locked`), plus the Visual Studio C++ Build Tools on Windows or Xcode command-line tools on Mac. Then run:

```
cd src-tauri
cargo tauri build
```
