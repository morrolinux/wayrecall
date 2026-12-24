# Build and test

Needs podman; nothing is installed on the host. Building downloads a precompiled ONNX Runtime (checked by hash), and needs CMake, for the Opus library it embeds (in the container).

```
podman build -t wayrecall-dev -f dev/Containerfile dev
dev/run cargo build --release
dev/run cargo test --workspace
dev/run dev/test-sway.sh     # headless end-to-end test, needs the release build
PODMAN_ARGS="--tmpfs /small:size=3m" dev/run dev/test-archive.sh   # the archive, full disk included
PODMAN_ARGS="$(dev/s3-env)" dev/run cargo test --release -p wayrecall-storage   # the S3 client against a real bucket
PODMAN_ARGS="$(dev/s3-env)" dev/run dev/test-s3.sh                              # the archive in a real bucket
PODMAN_ARGS="$(dev/s3-env)" dev/run dev/test-app-storage.sh                      # the app's Storage tab, same bucket

dev/run cargo build --release --workspace --bins --examples
dev/run dev/test-app.sh      # the app, driven with keyboard and mouse on made-up days
dev/run dev/test-audio.sh    # audio; with the model in .cargo-home/models, the transcription too

podman build -t wayrecall-service -f dev/service/Containerfile dev/service
dev/service/test.sh          # the systemd service; run on the host

podman build -t wayrecall-gnome -f dev/gnome/Containerfile dev/gnome
IMAGE=wayrecall-gnome dev/run dev/gnome/test.sh   # same, on headless GNOME
```

## The release tarball

```
podman build -t wayrecall-release dev/release
IMAGE=wayrecall-release dev/run dev/release/build.sh
```

## Releases

```
dev/release/release.sh 0.3.0      # on main: sets the version, commits, tags
git push origin main v0.3.0
```

From the tag, `.github/workflows/release.yml` builds and tests the tarball on Ubuntu 24.04, installs it to see that it starts, attests that it comes from that commit, and publishes the release. The notes are the commits since the release before; `gh release edit` changes them. A version such as `0.3.0-rc1` is published as a pre-release. The workflow refuses a tag that does not match the version in `Cargo.toml`.

Run by hand from the Actions tab, it only builds, and leaves the tarball as an artifact of the run.

## What has been tested

| Compositor | ext | wlr | portal |
|---|---|---|---|
| Sway 1.11 (headless, software rendering) | yes | yes | yes (xdpw 0.8.1, one screen) |
| niri 26.04 (NVIDIA, 4 screens) | not exposed | yes | **fails**: niri only offers DMA-BUF |
| GNOME 50.6 (headless, 2 screens, software rendering; Intel laptop, 1 screen) | not exposed | not exposed | yes |
| KDE Plasma, Hyprland, COSMIC | not tested | not tested | not tested |

The GNOME test answers the real consent dialog and covers two screens, restart without dialog, rotations, scaling, unplugging and replugging a screen, stopping from the panel, and pausing on a (mocked) session lock. On GNOME the first start shows a dialog: tick every screen and keep "Remember this selection" on.

The Sway test covers all eight output transforms on each backend. Scaling, hotplug and powered-off screens are covered for `ext` and `wlr` only.
