"""Checks removed one at a time: each must make a test fail.

Edit the list M, (file, original, replacement), and run on the host."""
import subprocess
R='./'
M=[('crates/core/src/store.rs','.is_some_and(|day| entry.day < day);','.is_some_and(|day| entry.day <= day);'),
('crates/core/src/retention.rs','.is_some_and(|day| entry.day < *day)','.is_some_and(|_| false)'),
('crates/core/src/retention.rs','Some(time::day(now_ms.checked_sub(keep)?))','Some(time::day(now_ms.saturating_sub(keep)))'),
('crates/core/src/retention.rs','is_none_or(|old| **old < *day)','is_none_or(|_| true)'),
('crates/core/src/store.rs','        retention.check()?;\n        Ok(retention)','        Ok(retention)'),
('crates/core/src/store.rs','if expired.covers(&entry) && !path.exists()','if !path.exists()'),
('src/dedup.rs','if age >= self.policy.at_least {','if false {'),
('src/dedup.rs','change > self.policy.small || age >= self.policy.small_every','change > self.policy.small'),
('src/dedup.rs','if self.size != other.size {','if false {'),
('src/dedup.rs','unix_ms.checked_sub(last.unix_ms)','Some(unix_ms.saturating_sub(last.unix_ms))'),
('src/dedup.rs','time::slot(unix_ms) != time::slot(last.unix_ms) &&','false &&')]
def t(): return subprocess.run(['dev/run','cargo','test','--workspace'],capture_output=True,text=True,cwd=R)
print('baseline',t().returncode)
for f,a,b in M:
    o=open(R+f).read()
    if o.count(a)!=1: print('PATTERN',o.count(a),a[:50]); continue
    open(R+f,'w').write(o.replace(a,b))
    try: r=t()
    finally: open(R+f,'w').write(o)
    print('compile-error' if 'could not compile' in r.stdout+r.stderr else ('caught' if r.returncode else 'SURVIVED'),f,a[:60],flush=True)
