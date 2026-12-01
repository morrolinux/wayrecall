"""Test helper: drive the interactive commands of wayrecall in a terminal.

pty-init.py KNOWN_PASSPHRASE|- BIN ARGS...   prints "passphrase|recovery"
"""
import os, pty, re, sys

known = sys.argv[1]
pid, fd = pty.fork()
if pid == 0:
    os.execv(sys.argv[2], sys.argv[2:])
text, answered = '', set()
while True:
    try:
        chunk = os.read(fd, 4096)
    except OSError:
        break
    if not chunk:
        break
    text += chunk.decode(errors='replace')
    new = re.search(r'(?:New passphrase|Passphrase): +([a-z][a-z -]+)\r?\n', text)
    if 'Passphrase: ' in text and known != '-' and 'known' not in answered:
        answered.add('known')
        os.write(fd, (known + '\n').encode())
    if 'to confirm' in text and 'new' not in answered:
        answered.add('new')
        # Wrong first, then right.
        os.write(fd, b'not the passphrase\n')
    if 'not it' in text and 'again' not in answered:
        answered.add('again')
        os.write(fd, (new.group(1) + '\n').encode())
status = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
recovery = re.search(r'Recovery key: (\S+)', text)
if status:
    sys.stderr.write(text)
    sys.exit(status)
echoed = text.count(new.group(1))
print(f'{new.group(1)}|{recovery.group(1) if recovery else ""}|{echoed}')
