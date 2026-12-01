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
dev/run cargo test --workspace
dev/run dev/test-sway.sh     # headless end-to-end test, needs the release build

podman build -t wayrecall-gnome -f dev/gnome/Containerfile dev/gnome
IMAGE=wayrecall-gnome dev/run dev/gnome/test.sh   # same, on headless GNOME
```

## Tested

| Compositor | ext | wlr | portal |
|---|---|---|---|
| Sway 1.11 (headless, software rendering) | yes | yes | yes (xdpw 0.8.1, one screen) |
| niri 26.04 (NVIDIA, 4 screens) | not exposed | yes | **fails**: niri only offers DMA-BUF |
| GNOME 50.6 (headless, 2 screens, software rendering; Intel laptop, 1 screen) | not exposed | not exposed | yes |
| KDE Plasma, Hyprland, COSMIC | not tested | not tested | not tested |

The GNOME test answers the real consent dialog and covers two screens, restart without dialog, rotations, scaling, unplugging and replugging a screen, stopping from the panel, and pausing on a (mocked) session lock. On GNOME the first start shows a dialog: tick every screen and keep "Remember this selection" on.

The Sway test covers all eight output transforms on each backend. Scaling, hotplug and powered-off screens are covered for `ext` and `wlr` only.

## Known limits

- Portal streams need shared-memory buffers; a compositor offering only DMA-BUF (niri 26.04) fails.
- GNOME ends the portal session whenever a screen changes rotation or scale. Wayrecall restarts it with the restore token. If the session ends with an unchanged layout, it is taken as a deliberate stop and wayrecall exits.
- Because of that, a stop made during a layout change is not recognised, and a session the compositor ends for another reason makes wayrecall exit.
- If a screen is missing when the session restarts, the portal shows the dialog again.
- A replugged screen is captured again only once every screen of the session is back.
- Screens added after a portal session starts are not picked up; a message says so.
- Capture pauses while logind reports the session as locked (`LockedHint`). Where the lock screen does not set it, or without logind, the lock screen is captured too.
- Portal streams are named by logical position; ambiguous ones become `stream-N`.
