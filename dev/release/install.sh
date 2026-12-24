#!/usr/bin/env bash
# Installs wayrecall for this user: the programs in ~/.local/bin (or $BINDIR)
# and the app in the desktop's menu. Run it again to update; a recording
# service already installed is restarted on the new program.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bindir=${BINDIR:-$HOME/.local/bin}
appdir=${XDG_DATA_HOME:-$HOME/.local/share}/applications
desktop=io.github.morrolinux.wayrecall.app.desktop

install -D -m 755 "$here/wayrecall" "$bindir/wayrecall"
install -D -m 755 "$here/wayrecall-app" "$bindir/wayrecall-app"
mkdir -p "$appdir"
sed "s|^Exec=wayrecall-app|Exec=\"$bindir/wayrecall-app\"|" "$here/$desktop" > "$appdir/$desktop"
command -v update-desktop-database >/dev/null && update-desktop-database -q "$appdir" || true

echo "installed in $bindir"
# Only a service that runs the program just installed is restarted. Without
# systemd, or a session of it, there is none.
running=$(systemctl --user show -P ExecStart wayrecall.service 2>/dev/null |
  sed -n 's/.*path=\([^ ;]*\).*/\1/p' | head -1) || true
if [[ -n $running && $(realpath -m "$running") == $(realpath -m "$bindir/wayrecall") ]]; then
  systemctl --user restart wayrecall.service
  echo "the recording service was restarted on the new version"
elif [[ -n $running ]]; then
  echo "the recording service runs $running, which was left as it is"
else
  echo "next: $bindir/wayrecall init, then $bindir/wayrecall service install"
fi
case ":$PATH:" in *":$bindir:"*) ;; *) echo "$bindir is not in PATH" ;; esac
