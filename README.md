# Maprisma LLM Monitor for COSMIC

**See at a glance when a local LLM is using your GPU, how much it holds, how full its context is, and who is using it.**

A native COSMIC panel applet (Rust/libcosmic) for people who run local models with **llama.cpp**, **Ollama**,
**LM Studio**, **vLLM** or **Strata**. It is one of the [Maprisma](https://github.com/maprisma) apps and the COSMIC port of
the Omarchy bar widget [LLM Monitor](https://github.com/uBruckhaus/omarchy-llm-usage), which stays as it is. It
uses the same collector.

- **Panel icon:** a chip. It is dim while no model is loaded. While a model is resident, it shows the GPU memory
  held by local models and how full the model's context is, with a thin fill line underneath, coloured from
  green to red as the context fills. It pulses while the GPU is generating.
- **Details (left click):**
  - **GPU memory:** the share held by LLM models, by the desktop and apps, and what is free.
  - **Context buffer:** the tokens in the context window and how full it is, in percent.
  - **Output buffer:** the tokens of the reply being generated, against its limit, with the share used.
  - **GPU activity:** load, temperature and power, plus the generation speed in tokens per second.
  - **System:** CPU and RAM.
  - **Runtimes:** llama.cpp, Ollama, LM Studio, vLLM and Strata, each with its state, model, context fill, VRAM, CPU, RAM
    and the programs connected to it.
  - **Free GPU memory** and **Open btop**.
  - **Open TaskManager:** shown only when a task manager is found, as `tmog` on your `PATH` or as an executable
    `taskmanager*.AppImage` / `tmog*.AppImage` in `~/Applications` (the newest name wins). It is only looked for,
    never run, until you click the button.
- **Right click:** opens btop.

The data comes from `scripts/llm-monitor.py`, which streams one JSON snapshot per **Refresh interval** (5 seconds
by default; configurable in Settings from 2 to 60 seconds, 2 seconds while the window or popup is open). It only
reads `/proc`, sysfs (AMD GPUs), NVIDIA's NVML (`libnvidia-ml.so.1`, loaded in-process via `ctypes` on NVIDIA GPUs)
and (unless disabled) the runtimes' local APIs, and starts no other program (up to 0.3.1 it projected the
context's VRAM with `llama-fit-params` from the llama-server's own folder, which whoever starts that server
chooses, so that measurement is gone). Model lists are cached per **Runtime API** (every 1 minute by default;
configurable from 30 s to 10 min, or **Off** to stop all local HTTP requests and port probes while GPU, VRAM, CPU,
RAM and connected clients keep updating). It never starts or stops a runtime on its own. Only **Free GPU
memory** (`scripts/free-gpu.sh`) does, when you click it: it stops the runtimes' systemd services, while LM
Studio keeps running and unloads its models. Its notification, in the interface language, says what was
stopped and what could not be (plain text, no markup).

## F12: a screenshot with a note

While the popup (or the KDE window) is open, **F12** (without Ctrl, Shift, Alt or Super) saves a picture of it,
for telling what is wrong with it:

- **Only on F12.** Nothing is captured at any other time, and only this app's own popup or window: libcosmic draws
  it once more into memory (iced's `window::screenshot`) and the app encodes that as PNG. No screen capture tool
  or portal runs, nothing else on the screen is in it, and nothing is uploaded or sent anywhere.
- **Where:** `~/Pictures/Maprisma LLM Monitor/maprisma-llm-monitor-<date>-<time>.png` (the pictures folder from
  `~/.config/user-dirs.dirs` when it is set there; that file is only read when it is a small regular file). The
  popup then names the file and asks **What is wrong? (optional)**; **Enter** or **Done** saves the text next to
  the picture as a `.txt` with the same name (at most 4000 characters; no text, no file), **Esc** skips it, and
  closing the popup keeps what was typed.
- **Private files:** the folder is made `0700` when missing and only used when it is a real folder (not a link) of
  yours that no one else can write to; pictures and notes are new `0600` files created inside that folder,
  never written through a link or over an existing file or note (`-2`, `-3` … are added instead), and a file that
  cannot be written completely is removed again.
- **Off:** switch **F12 saves a screenshot** off in the popup (stored as `"screenshot_key": false` in
  `config.json`, see below).

The KDE tray icon's menu is drawn by Plasma and has no F12.

## Corners

**Corners** in the popup or window: *Like the desktop (… px)* (the default: the COSMIC theme's corner radius, 16,
8 or 2 px by COSMIC Settings › Appearance; on KDE the theme libcosmic loads there, normally 16 px), *Slightly
rounded (6 px)*, *Rounded (12 px)* or *Square*. Cards and the popup's frame take the full radius, buttons, menu
rows and fields at most 8 px, small parts (meter tracks, fills, legend swatches) at most 4 px; the runtime dots and
the status pill stay round, or square in *Square*. The panel icon and the KDE window's own frame keep the
desktop's corners. Stored as `"corners"` in `config.json`; *Like the desktop* removes it again.

## Install

Needs `python3` (standard library only), Rust (cargo), and COSMIC or KDE Plasma. btop is optional.

```sh
./install.sh
```

Then add **Maprisma LLM Monitor** in COSMIC Settings › Desktop › Panel › Applets.

## Tests

```sh
env -u DISPLAY -u WAYLAND_DISPLAY python3 -m unittest discover -s tests
```

MIT license.

## Windows

A standalone, portable Windows (x64) desktop & system-tray build lives in `windows_app/` (Rust/`eframe` — no Python runtime required). It shares the 8-language translations, tracks **NVIDIA** GPUs via `nvml.dll` and **AMD / Intel** GPUs via Windows Registry + PDH performance counters, queries local **llama.cpp**, **Ollama**, **LM Studio**, **vLLM**, and **Strata** APIs (configurable or `Off`), and includes **Free GPU memory** and **Open TaskManager** actions.

Download `Maprisma-LLM-Monitor-Windows-x64.zip` from GitHub Releases, extract it, and run `Maprisma-LLM-Monitor.exe` (or build from `windows_app/` with `cargo build --release`).

## KDE Plasma

On KDE Plasma 6.8 (Wayland), run `./install.sh`, then open **Maprisma LLM Monitor**
from the application launcher. `maprisma-llm-monitor --window` opens the same details
and actions as the COSMIC popup in a resizable window. Only one window runs per session.
The window uses the installed application's icon and title.

The installer also installs `maprisma-llm-monitor-tray` and an autostart entry for KDE and Hyprland
(`OnlyShowIn=KDE;Hyprland;`, in `~/.config/autostart/io.github.ubruckhaus.CosmicMaprismaLlmMonitor.Tray.desktop`,
or under `$XDG_CONFIG_HOME`). Start the tray manually for the current session, or log
out and back in. Left click toggles the window; the menu offers **Open Maprisma LLM
Monitor** and **Quit tray**. Quitting the tray leaves an open window running. The tray
reconnects when Plasma's StatusNotifierWatcher restarts and allows only one tray per
session. Its tooltip shows the panel's memory/context text, or “No local model loaded”.
It runs the same lightweight streaming collector, without polling extra services.
The COSMIC panel applet and shared scripts remain unchanged.

Rust checks: `cargo test` and `cargo build --release --offline`.

Interface language follows the first non-empty `LC_ALL`, `LC_MESSAGES`, or
`LANG` value, falling back to English for unknown languages. Choose **Language**
in the applet popup, window, or tray menu to select System or one of the eight
built-in languages. Changes apply immediately (other running interfaces refresh
with their next collector update). The setting is saved in
`$XDG_CONFIG_HOME/maprisma-llm-monitor/config.json`, or
`~/.config/maprisma-llm-monitor/config.json` by default. The same file holds the F12, Corners, **Refresh interval**
(`"refresh_interval"`: 2, 5, 10, 30 or 60 s), **Runtime API** (`"api_poll_interval"`: 0 for Off, or 30, 60, 120,
300, 600 s), **App skin** (`"skin"`: Native, Synthwave, Cozy, Terminal, Disco or Zen; Native follows the desktop theme)
and the `--window` window's last size and position (`"window_size"`, `"window_position"`); files without them stay
valid. The file is written through a new temporary file beside it (`0600`, then renamed into place).

The English-key catalogs in `translations/` were imported from the read-only
Omarchy `I18n.js`; port-specific strings live in `translations/extra/`.
After editing catalogs, run `tools/gen-translations` to refresh the Rust assets
compiled into both binaries. No translations are downloaded. Check coverage
with `python3 -m unittest discover -s tests -p test_translations.py` and locale
fallback with `cargo test --offline`.
