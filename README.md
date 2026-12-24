<div align="center">

<img src="site/assets/favicon.svg" width="112" alt="Wayrecall logo">

# Wayrecall

**A private memory for your Linux desktop.**

It remembers what was on your screens and, if you ask it to, what was said, and lets you search it.<br>
Everything is read on your own PC and kept encrypted. For Wayland.

[![Release](https://img.shields.io/github/v/release/morrolinux/wayrecall?label=release&color=ffaa3c)](https://github.com/morrolinux/wayrecall/releases/latest)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-6b9ff0.svg)](LICENSE)
[![Wayland](https://img.shields.io/badge/desktop-Wayland-6fcb8e.svg)](#desktops)
[![Written in Rust](https://img.shields.io/badge/written%20in-Rust-orange.svg)](docs/BUILDING.md)

[Website](https://morrolinux.github.io/wayrecall/) •
[Download](https://github.com/morrolinux/wayrecall/releases/latest) •
[Features](#features) •
[Manual](docs/MANUAL.md) •
[Build from source](docs/BUILDING.md) •
[Design and threat model](DESIGN.md)

<a href="https://morrolinux.github.io/wayrecall/"><img src="docs/media/scene.webp" alt="A scene in Wayrecall: an email and a video call side by side, with the words “delivery” and “Thursday” highlighted on the screen and in the transcript, above a timeline of screens, microphone and system audio" width="100%"></a>

<sub>One search, two answers: the email that was open, and the sentence said in the call. Made-up data.</sub>

</div>

---

You saw it somewhere: in an email, a chat, a page you closed. Wayrecall takes a
picture of your screens every 5 seconds, reads the text in it, and finds it
again when you type the words you remember. It works on your processor, with no
cloud service and no account.

**NOTE: Wayrecall is at an early stage, and its encryption has had no external
review. Read [what it does not protect you from](#privacy) before you rely on
it.**

## Features

- **Your day, cut into scenes.** A new card starts when you move on to
  something else, so you look through a handful of scenes instead of thousands
  of screenshots.
- **One search for seen and said.** The words can be on a screen, in a
  sentence, or some in one and some in the other. They are marked on the
  picture itself.
- **Transcription on your PC.** Microphone, what the PC plays, or both, as
  separate tracks, in 25 European languages. Off until you ask for it: it
  records the people you talk to as well.
- **Encrypted as it is taken.** The recorder uses a public key: it never needs
  your passphrase and cannot read what it wrote. A FIDO2 security key, such as
  a YubiKey, can open the archive too.
- **Pause and forget.** Stop for a few minutes, or delete the last ones, from
  the tray, the app or the command line.
- **Old things go by themselves.** You choose how long pictures, sound and text
  are kept, and see how much space that takes.
- **Your own storage, if you want.** The archive can live in an S3 bucket
  (Garage at home, or any S3 service), encrypted before it leaves.
- **Searchable by AI agents, within limits.** A built-in MCP server gives an
  agent such as Claude Code text only, for the time you choose, with the
  secrets it recognises hidden.

## Install

Download the tarball from the
[releases](https://github.com/morrolinux/wayrecall/releases/latest). It is for
x86_64, and runs on any distribution with glibc 2.39 or later: Ubuntu 24.04,
Debian 13, Fedora 40, Arch, and newer.

```sh
tar xf wayrecall-*-linux-x86_64.tar.gz
wayrecall-*-linux-x86_64/install.sh
```

This puts two programs in `~/.local/bin` and the app in the menu, without sudo.
Run it again with a newer release to update.

Then create the archive, and record from every login:

```sh
wayrecall init              # shows the passphrase and the recovery key, once: write them down
wayrecall service install
wayrecall-app               # look through it
```

To record what is said too, download the model once (670 MB) and turn it on:

```sh
wayrecall speech download
wayrecall settings --audio mic,system
wayrecall service stop && wayrecall service start
```

Everything else is in the [manual](docs/MANUAL.md).

<details>
<summary>Check where a tarball comes from</summary>

Every release is built by this repository's workflow, which signs a statement
saying so. With GitHub's `gh`:

```sh
gh attestation verify wayrecall-*.tar.gz --repo morrolinux/wayrecall
```

</details>

## Desktops

| Desktop | State | Notes |
|---|---|---|
| GNOME | works | Through the portal: it asks once which screens to share. The tray icon needs the AppIndicator extension. |
| Sway | works | Captured directly, without a dialog. |
| niri | works | Captured directly, without a dialog. |
| KDE Plasma, Hyprland, COSMIC | not tested | They may work: [tell us how it went](https://github.com/morrolinux/wayrecall/issues). |
| X11 | no | Wayland only. |

What was tested, and how, is in [docs/BUILDING.md](docs/BUILDING.md#what-has-been-tested).

## Privacy

The recording service has no network access, unless you choose to keep the
archive in a bucket. The app captures nothing, and locks after 15 minutes
without use. What this does **not** protect you from:

- The encryption has had no external review.
- A malicious program running as you, while the archive is unlocked, can read it.
- Passwords visible on a screen are recorded like anything else.
- Lose both the passphrase and the recovery key, and nobody can open the archive.

The whole design, with its threat model, is in [DESIGN.md](DESIGN.md).

## Contributing

Issues and pull requests are welcome, above all reports from the desktops not
tested yet. Building needs only podman: see [docs/BUILDING.md](docs/BUILDING.md).

## Licence

GPL-3.0-or-later, see [LICENSE](LICENSE). What the programs contain from others
keeps its own licence: the texts are in `THIRD-PARTY-LICENSES.txt`, in every
release. The transcription model, downloaded apart, is NVIDIA Parakeet TDT 0.6b
v3, CC-BY-4.0.
