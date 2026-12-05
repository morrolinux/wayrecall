"""Checks removed one at a time: each must make a test fail.

Edit the list M, (file, original, replacement), and run on the host."""
import subprocess
R='./'
M=[('crates/core/src/store.rs','.is_some_and(|day| entry.day < day);','.is_some_and(|day| entry.day <= day);'),
('crates/core/src/retention.rs','.is_some_and(|day| entry.day < *day)','.is_some_and(|_| false)'),
('crates/core/src/retention.rs','Some(time::day(now_ms.checked_sub(keep)?))','Some(time::day(now_ms.saturating_sub(keep)))'),
('crates/core/src/retention.rs','is_none_or(|old| **old < *day)','is_none_or(|_| true)'),
('crates/core/src/store.rs','        retention.check()?;\n        Ok(retention)','        Ok(retention)'),
('crates/core/src/store.rs','if (expired.covers(&entry) || entry.seq < sent) && !path.exists()','if (entry.seq < sent) && !path.exists()'),
('crates/core/src/store.rs','if (expired.covers(&entry) || entry.seq < sent) && !path.exists()','if expired.covers(&entry) && !path.exists()'),
('src/dedup.rs','if age >= self.policy.at_least {','if false {'),
('src/dedup.rs','change > self.policy.small || age >= self.policy.small_every','change > self.policy.small'),
('src/dedup.rs','if self.size != other.size {','if false {'),
('src/dedup.rs','unix_ms.checked_sub(last.unix_ms)','Some(unix_ms.saturating_sub(last.unix_ms))'),
('src/dedup.rs','time::slot(unix_ms) != time::slot(last.unix_ms) &&','false &&'),
# The bucket (needs PODMAN_ARGS="$(dev/s3-env)" for the client's own checks).
('crates/core/src/remote.rs','if age < self.delay {','if false {'),
('crates/core/src/remote.rs','        self.send_epochs()?;\n        let sent = self.send_packs(until, &mut progress);','        let sent = self.send_packs(until, &mut progress);\n        self.send_epochs()?;'),
('crates/core/src/remote.rs','body.len() as u64 == entry.len && Hash::of(&body) == entry.hash','body.len() as u64 == entry.len'),
('crates/core/src/remote.rs','                fs::remove_file(&path)?;\n','                \n'),
('crates/core/src/remote.rs','if small.len() < MERGE_AFTER {','if true {'),
('crates/core/src/remote.rs','if entry.level == level && old && *entry.day < *until {','if entry.level == level && old {'),
('crates/core/src/remote.rs','if entry.level == level && old && *entry.day < *until {','if old && *entry.day < *until {'),
('crates/core/src/remote.rs','if objects.keys().any(|first| *first >= chain.len() as u64) {','if false {'),
('crates/core/src/remote.rs','                && sealed.endpoint == self.endpoint\n','\n'),
('crates/core/src/remote.rs','                && sealed.bucket == self.bucket,',','),
('crates/core/src/remote.rs','if expired.covers(&entry) || !path.exists() {','if !path.exists() {'),
('crates/core/src/store.rs','ensure!(bytes.len() as u64 == expected, "the bucket sent another size");',''),
('crates/core/src/store.rs','        for level in Level::ALL {\n            if let Some(day) = retention.cutoff(level, now_ms) {\n                changed |= expired.advance(level, &day);\n            }\n        }','        for entry in &old {\n            if let Some(day) = retention.cutoff(entry.level, now_ms) {\n                changed |= expired.advance(entry.level, &day);\n            }\n        }'),
('crates/core/src/manifest.rs','entry.seq == i && entry.prev == self.prev','entry.prev == self.prev'),
('crates/storage/src/lib.rs','if !(200..300).contains(&status) {','if false {'),
('crates/storage/src/lib.rs','404 => Ok(None),','404 => Ok(Some(body)),'),
('crates/storage/src/lib.rs','if tag(&text, "IsTruncated") != Some("true") {','if true {'),
('crates/storage/src/lib.rs','200..300 | 404 => Ok(()),','_ => Ok(()),'),]
def t(): return subprocess.run(['dev/run','cargo','test','--workspace'],capture_output=True,text=True,cwd=R)
print('baseline',t().returncode)
for f,a,b in M:
    o=open(R+f).read()
    if o.count(a)!=1: print('PATTERN',o.count(a),a[:50]); continue
    open(R+f,'w').write(o.replace(a,b))
    try: r=t()
    finally: open(R+f,'w').write(o)
    print('compile-error' if 'could not compile' in r.stdout+r.stderr else ('caught' if r.returncode else 'SURVIVED'),f,a[:60],flush=True)
