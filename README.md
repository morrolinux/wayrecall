# wayrecall

Private, local screen and audio memory for any Wayland desktop. **Current state: screen and audio capture into an encrypted local archive, with search of what was on the screen and of what was said, read back from the command line or from a first version of the app.** Unchanged pictures are left out and old ones deleted.

The encryption has had no external review. Design and threat model: `DESIGN.md`. Pictures are encrypted as they are taken, with a public key: recording never needs the passphrase and cannot read what it wrote. Losing both the passphrase and the recovery key makes the archive unreadable.

## Capture backends

| Backend | Protocol | Consent |
|---|---|---|
| `ext` | ext-image-copy-capture-v1 | none |
| `wlr` | wlr-screencopy-unstable-v1 | none |
| `portal` | xdg-desktop-portal ScreenCast + PipeWire | dialog, then a restore token where supported |

`auto` picks the first one available, in that order. No external program is run; the libraries needed are `libpipewire-0.3` and glibc 2.39 or later.

## Install

Releases have a tarball for x86_64 that runs on any distribution with glibc 2.39 or later (Ubuntu 24.04, Debian 13, Fedora 40 and later, Arch):

```
tar xf wayrecall-*-linux-x86_64.tar.gz && wayrecall-*-linux-x86_64/install.sh
```

To check that a tarball was built by this repository's workflow, with GitHub's `gh`:

```
gh attestation verify wayrecall-*.tar.gz --repo morrolinux/wayrecall
```

`install.sh` puts both programs in `~/.local/bin` and the app in the menu; run it again to update. To build one: `podman build -t wayrecall-release dev/release && IMAGE=wayrecall-release dev/run dev/release/build.sh`.

## Use

```
wayrecall init                          # once, in a terminal: shows passphrase and recovery key
wayrecall run                           # every 5 seconds, until Ctrl+C
wayrecall status                        # no passphrase needed
wayrecall pause [MINUTES]               # record nothing for a while, or until resume
wayrecall resume
wayrecall forget MINUTES                # delete the last minutes, up to a day
wayrecall search WORDS [--export DIR]   # when the words were on screen, and the pictures
wayrecall list                          # today; --from / --to for other periods
wayrecall export --out DIR              # plain files, delete them when done
wayrecall retention [--full DAYS] [--apply]   # defaults: full pictures 5 days, reduced 90
wayrecall verify [--deep]               # --deep also decrypts everything
wayrecall change-passphrase
wayrecall key add NAME                  # a security key (YubiKey...) opens it too, with its PIN
```

The recorder puts an icon in the tray, where the desktop has one (GNOME needs the AppIndicator extension), with the same: pause for the minutes chosen in `settings --pause-minutes` or until resumed, resume, forget the last minutes (`--forget-minutes`), open the app. `run --no-tray` leaves it out. The app has them too, in Settings, Recorder, where the minutes offered are chosen.

A pause takes effect within a second, also before the recorder starts, and lasts until its end, `resume`, or the next login. It is noted in the archive, as pauses while the screen is locked are. `status` says whether the recorder runs and until when it is paused.

`forget` deletes whole time slots (5 minutes unless changed), so also some time before: it says from when. The recorder cannot read what it wrote, so it deletes packs, those being written too, and drops what it still holds in memory (text not read yet, audio, what is said). The packs already in the bucket are deleted there, if the key to write may delete: a bucket that ignores it keeps them. The search index drops that time when next brought up to date. Which packs hold which minutes is known only here, for a day, in `recent.json`: neither the packs nor the manifest say more than the day.

Text is read on the PC, from every full picture stored, by a background thread at the lowest priority (`--no-ocr` turns it off). Passwords and messages on the screen are read too, and text is kept 90 days against 5 for pictures: use `wayrecall retention --text DAYS`. Reading adds about 160 MB of memory and is limited to 40% of one core on average; when a screen changes faster, some pictures are not read. The search index is encrypted and can be deleted at any time.

MCP clients (an LLM's app) can search what was seen and said, read the text of a screen at a moment, and read what was said, through four read-only tools: `search`, `screen_text`, `what_was_said`, `time_exposed`. Only text, never pictures. The server is started by the user, from the app (Settings, MCP: passphrase, Start) or with `wayrecall mcp serve`; it unlocks the archive, answers only for the time chosen (in the app, in `mcp.json`, or `--hours N` / `--from DAY --to DAY`), refuses while the screen is locked, and runs until stopped (`wayrecall mcp stop`). The client runs `wayrecall mcp`, which holds no key and passes its messages to the server over a socket only this user can open:

```json
"mcpServers": { "wayrecall": { "command": "/home/you/.local/bin/wayrecall", "args": ["mcp"] } }
```

It does not start by itself unless asked ("Start the server when this app is unlocked"), and never without a time chosen. Each call is written to `$XDG_RUNTIME_DIR/wayrecall/mcp-*.log`, without what it gave back. Secrets in the text are hidden from it, as `[password]`, `[token]`…: keys in known formats, values after a name (`password: x`), cards and IBANs by their check, this archive's own keys, long random strings, words unlike those usually read on this PC (learned from the search index), words near a label such as "Password" or "PIN", and passwords given to be recognised. **It is not perfect**: a password made of words, alone on screen and not given, goes through. Prefer a model that runs on this PC, and passwords made by a password manager.

```
wayrecall search --redact WORDS         # as an MCP client would see it
wayrecall mcp serve --hours 24          # answer MCP clients on the last day; mcp stop, mcp status
wayrecall redact add [--stdin]          # a password to hide; no passphrase needed
wayrecall redact import EXPORT.csv      # those of a password manager's export
wayrecall redact stats                  # how much each way finds, to choose the thresholds
wayrecall redact status | remove | forget
```

Passwords given are kept as hashes keyed with a salt of the archive, each encrypted to the account; giving one needs no passphrase.

Building downloads a precompiled ONNX Runtime (checked by hash), and the program needs glibc 2.39. Recognition models: PP-OCRv6 tiny, Apache-2.0, see `crates/ocr/models`.

Audio is recorded only when asked for, and **other people are recorded too**:

```
wayrecall speech download               # once: 670 MB, the model that writes down what is said
wayrecall run --audio mic,system        # microphone, what the PC plays, or both
wayrecall audio off | on                # also while recording, within a second
wayrecall search WORDS --export DIR     # also what was said, with its sound
```

Tracks are separate, Opus at 24 kbit/s, in pieces of up to 30 seconds. Audio pauses while the screen is locked (the lock is checked at every capture, so up to one interval later); then, and when off, the microphone is closed. Silence takes no room. The desktop shows the microphone in use; nothing shows that the PC's own sound is recorded, so the service sends a notification when it starts. `audio off` lasts until `audio on` or the next login.

What is said is written down on the PC, in 25 European languages recognised by themselves, at the lowest priority. The model takes about 1 GB of memory while somebody speaks and is dropped after 5 minutes of silence. Audio is kept 30 days and the transcript 90: `wayrecall retention --audio DAYS --text DAYS`. `--no-transcription` records the sound only. Without headphones the microphone hears the speakers too, and the same words are found twice. `speech download` is the only command that uses the network; `--from DIR` installs the files from a folder. Hashes are fixed in the program.

To look through it (prototype):

```
wayrecall-app [--archive DIR] [--lock-after MINUTES]
```

Scenes as cards, the newest first; one search over what was seen and said; inside a scene the screens in their places (click for one alone, Esc for all, drag the edges), time from left to right, and the sound. It captures nothing and has no network. It locks after 15 minutes without use, but **not yet when the session is locked**. While it is on a screen that is being recorded, what it shows is recorded again. Needs OpenGL (EGL), libxkbcommon and ALSA (`libasound`).

To record in the background from every login (systemd user service):

```
install -D target/release/wayrecall ~/.local/bin/wayrecall   # not from the build folder
~/.local/bin/wayrecall service install [--interval 5] [--audio mic,system]
wayrecall service start | stop | status | remove
```

How it records is in the archive's settings, read at every start: `wayrecall settings` shows them, and changes them with `--interval SECONDS`, `--ocr on|off`, `--quality 1-100`, `--audio mic,system|none`, `--transcription on|off`, `--slot` and `--screens`. Options given to `service install` change them as well; options given to `run` hold for that run only. wayrecall-app changes them too, from its gear, also while locked: the file is not encrypted.

Stopping the sharing from the desktop's panel, or declining the dialog, stops the service until `service start` or the next login; a crash restarts it. If it ends on an error a desktop notification says so. It has no network access, unless the archive goes to a bucket, and its memory is kept out of swap. Installing also adds a desktop file, so that the portal knows wayrecall by name and its consent holds from any terminal.

To keep the archive in an S3 bucket instead (Garage at home, or any S3 service), encrypted before it leaves:

```
wayrecall storage set --endpoint https://s3.example.org --bucket wayrecall-pc --region REGION [--delay SECONDS]
wayrecall storage check     # what the keys allow, and what that means
wayrecall storage leave     # back to this PC only: everything comes back, then the bucket is emptied
wayrecall storage status | verify
```

`set` asks for two keys: one that writes, stored readable by this user only so that recording needs no unlocking, and one that reads, stored encrypted to the account. Use a bucket for each PC and keys that do only that. The recorder sends each pack when its time slot closes (or `--delay` seconds later), keys of months and manifests first, and deletes it here once the bucket confirmed it; what is already here is sent too. Reading takes from the bucket what is no longer here, and checks it as anything else. Without network, packs wait here; at 20 GiB (`--buffer`) recording pauses with a notification until they are sent. The retention deletes in the bucket too, if the key to write may delete. The bucket is then the only copy: back it up elsewhere, with keys this PC does not have. Run `service install` again after `storage set`: the service needs the network from then on. The app does the same from its gear, Storage, also while locked, and installs the service again by itself. Both keys stay on this PC, in `storage.json`: the bucket cannot keep the keys that open it. The key to read is encrypted so that only the passphrase opens it.

`storage leave` brings every pack back, each checked against the manifest, and only then deletes from the bucket what this PC put there and forgets the bucket; stopped halfway, it can be run again. The recorder must be stopped meanwhile, and `service install` run again after, to take the network away. In the app: Storage, "on this PC only"; it stops the service, and installs it again without network, by itself. While much waits to be sent, or comes back, a bar under the search says how far it went; the size shown there counts what is in the bucket too.

Reading commands ask for the passphrase (`--recovery` for the recovery key, `--key` for a security key).

A FIDO2 security key, such as a YubiKey, can open the archive instead of the passphrase: `wayrecall key add NAME` asks for the passphrase, then for the key's PIN and two touches. The key must have a PIN, and it is always asked. Add a spare key the same way; `key list` and `key remove NAME` show and take them away, though copies of the account file made before (as the one in a bucket) still open with a removed key. The app then offers "Use a security key" on its lock screen. Keys need libfido2 (`libfido2` on Fedora, `libfido2-1` on Debian and Ubuntu), loaded only when a key is used. The passphrase and the recovery key keep working: keep them. What is being recorded can be read once its time slot (5 minutes; `wayrecall settings --slot 1|2|5|10`) is over or recording stops. Nothing can be kept longer than text.

Every screen is captured unless some are chosen: `wayrecall settings --screens DP-1,DP-2` (`all` for all again; `wayrecall probe` lists the names). It also holds for the service, from its next start. `run --output NAME` overrides it.

A screen that did not change is stored again only every 5 minutes; a tiny change (a caret, a clock) at most every 30 seconds, so the last 30 seconds of tiny changes are lost when recording stops. `--keep-all` stores every full picture. `--verbose` prints a line per capture: in a visible terminal those lines change the screen and defeat this. A reduced picture is stored at most once a minute.

Retention counts whole UTC days and is applied 5 minutes after recording starts, then hourly. It trusts the system clock: one set far ahead deletes everything listed as old. Deleted files are not overwritten on disk.

For trying the capture: `wayrecall probe`, `wayrecall shot --dry-run`, and `--debug-plain DIR`, which writes plain, **not encrypted** JPEG files.

## Build and test

Needs podman; nothing is installed on the host. Building needs CMake, for the Opus library it embeds (in the container).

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

- Audio is not tested with Bluetooth headsets (opening their microphone may switch them to the low-quality call profile) or with changing devices.
- Portal streams need shared-memory buffers; a compositor offering only DMA-BUF (niri 26.04) fails.
- GNOME ends the portal session whenever a screen changes rotation or scale. Wayrecall restarts it with the restore token. If the session ends with an unchanged layout, it is taken as a deliberate stop and wayrecall exits.
- A restart of PipeWire is told apart from a stop, and recording resumes.
- Because of that, a stop made during a layout change is not recognised, and a session the compositor ends for another reason makes wayrecall exit.
- If a screen is missing when the session restarts, the portal shows the dialog again.
- A replugged screen is captured again only once every screen of the session is back.
- Screens added after a portal session starts are not picked up; a message says so.
- Capture pauses while logind reports the session as locked (`LockedHint`). Where the lock screen does not set it, or without logind, the lock screen is captured too.
- Portal streams are named by logical position; ambiguous ones become `stream-N`.

## Licence

GPL-3.0-or-later: see `LICENSE`. What the programs contain from others keeps its own licence; the texts are in `THIRD-PARTY-LICENSES.txt`, in every release, written by `dev/release/licenses.py`. The transcription model, downloaded apart, is NVIDIA Parakeet TDT 0.6b v3, CC-BY-4.0.
