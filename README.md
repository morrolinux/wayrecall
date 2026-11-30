# wayrecall

Private, local screen and audio memory for any Wayland desktop. **Current state: screen capture prototype only.** No audio, OCR, search, deduplication, retention or encryption yet.

> Images written with `--out` are plain JPEG files (mode 0600), **not encrypted**.

## Capture backends

| Backend | Protocol | Consent |
|---|---|---|
| `ext` | ext-image-copy-capture-v1 | none |
| `wlr` | wlr-screencopy-unstable-v1 | none |
| `portal` | xdg-desktop-portal ScreenCast + PipeWire | dialog, then a restore token where supported |

`auto` picks the first one available, in that order. No external program is run; the only non-base library needed is `libpipewire-0.3`.

## Use

```
wayrecall probe
wayrecall shot                                  # dry run, writes nothing
wayrecall run --interval 5 --out DIR
wayrecall run --backend portal --output DP-1 --out DIR
```

## Build and test

Needs podman; nothing is installed on the host.

```
podman build -t wayrecall-dev -f dev/Containerfile dev
dev/run cargo build --release
dev/run cargo test
dev/run dev/test-sway.sh     # headless end-to-end test, needs the release build
```

## Tested

| Compositor | ext | wlr | portal |
|---|---|---|---|
| Sway 1.11 (headless, software rendering) | yes | yes | yes (xdpw 0.8.1, one screen) |
| niri 26.04 (NVIDIA, 4 screens) | not exposed | yes | **fails**: niri only offers DMA-BUF |
| GNOME, KDE Plasma, Hyprland, COSMIC | not tested | not tested | not tested |

The Sway test covers all eight output transforms on each backend. Scaling, hotplug and powered-off screens are covered for `ext` and `wlr` only.

## Known limits

- Portal streams need shared-memory buffers; a compositor offering only DMA-BUF (niri 26.04) fails.
- If the user ends sharing, the portal backend reports errors but does not reconnect.
- Screens added after a portal session starts are not picked up.
- Portal streams are named by logical position; ambiguous ones become `stream-N`.
