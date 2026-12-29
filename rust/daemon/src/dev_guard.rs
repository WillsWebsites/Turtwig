//! A Labs dev stack detaches its services. Track only stacks seen under our SDK
//! processes, and only groups both registered by Labs and witnessed as children.
//! A separate guard survives a daemon crash. No scanning old checkouts or PID 1.
pub(crate) mod containers;
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::{ffi::OsStringExt, fs::OpenOptionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Id {
    pid: i32,
    sec: u64,
    usec: u64,
}

fn info(pid: i32) -> Option<libc::proc_bsdinfo> {
    if pid <= 1 {
        return None;
    }
    // SAFETY: kernel writes a fixed-size BSD info struct. Reject short reads.
    unsafe {
        let mut b: libc::proc_bsdinfo = std::mem::zeroed();
        let size = std::mem::size_of_val(&b) as i32;
        let n = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut b as *mut libc::proc_bsdinfo).cast(),
            size,
        );
        (n == size && b.pbi_pid == pid as u32 && b.pbi_uid == libc::geteuid()).then_some(b)
    }
}

fn identity(b: &libc::proc_bsdinfo) -> Id {
    Id {
        pid: b.pbi_pid as i32,
        sec: b.pbi_start_tvsec,
        usec: b.pbi_start_tvusec,
    }
}

impl Id {
    // A failed inspection alone isn't evidence of exit.
    fn gone(self) -> bool {
        if let Some(b) = info(self.pid) {
            return b.pbi_status == libc::SZOMB || identity(&b) != self;
        }
        (unsafe { libc::kill(self.pid, 0) == -1 })
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }

    fn in_group(self, group: i32) -> bool {
        info(self.pid)
            .is_some_and(|b| b.pbi_status != libc::SZOMB && identity(&b) == self && b.pbi_pgid == group as u32)
    }
}

fn cwd(pid: i32) -> Option<PathBuf> {
    // SAFETY: as above, with the fixed-size vnode paths. Bound the string by its field size.
    unsafe {
        let mut p: libc::proc_vnodepathinfo = std::mem::zeroed();
        let size = std::mem::size_of_val(&p) as i32;
        if libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&mut p as *mut libc::proc_vnodepathinfo).cast(),
            size,
        ) != size
        {
            return None;
        }
        let bytes = p
            .pvi_cdir
            .vip_path
            .iter()
            .flatten()
            .take_while(|&&b| b != 0)
            .map(|&b| b as u8)
            .collect();
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
}

fn list(pid: i32, group: bool) -> impl Iterator<Item = i32> {
    let mut pids = [0i32; 256];
    let size = std::mem::size_of_val(&pids) as i32;
    // SAFETY: these libproc wrappers take capacity in bytes, return PID count.
    let count = unsafe {
        if group {
            libc::proc_listpgrppids(pid, pids.as_mut_ptr().cast(), size)
        } else {
            libc::proc_listchildpids(pid, pids.as_mut_ptr().cast(), size)
        }
    };
    pids.into_iter().take(count.max(0) as usize).filter(|p| *p > 1)
}

fn read(path: &Path, limit: u64) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut text = String::new();
    file.take(limit).read_to_string(&mut text).ok()?;
    Some(text)
}

fn checkout(b: &libc::proc_bsdinfo) -> Option<PathBuf> {
    if !b.pbi_comm.starts_with(&b"bun\0".map(|c| c as i8)) {
        return None;
    }
    let root = cwd(b.pbi_pid as i32)?.join(".alchemy");
    if read(&root.join("dev.pid"), 32)?.trim() != b.pbi_pid.to_string() {
        return None;
    }
    Some(root)
}

// macOS ps lstart is ctime without the trailing newline. Never launch a
// subprocess per entry in a potentially stale or malformed ledger.
fn started(sec: u64) -> Option<String> {
    let mut buf = [0i8; 32];
    let time: libc::time_t = sec.try_into().ok()?;
    // SAFETY: ctime_r requires 26 bytes and returns a terminated string on success.
    unsafe {
        let stamp = libc::ctime_r(&time, buf.as_mut_ptr());
        if stamp.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(stamp).to_str().ok()?.trim().to_owned())
    }
}

fn command(pid: i32) -> Option<String> {
    let output = Command::new("/bin/ps")
        .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

// SDK stop and provider exit are both asynchronous. Never wait on the chat path.
pub fn watch(pid: u32) {
    static TX: OnceLock<mpsc::Sender<Id>> = OnceLock::new();
    let Some(owner) = info(pid as i32).as_ref().map(identity) else {
        return;
    };
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || discover(rx));
        tx
    });
    let _ = tx.send(owner);
}

fn discover(rx: mpsc::Receiver<Id>) {
    let mut owners = HashSet::new();
    let mut guards: HashMap<Id, Child> = HashMap::new();
    let mut ignored = HashSet::<Id>::new();
    loop {
        if owners.is_empty() && guards.is_empty() {
            let Ok(owner) = rx.recv() else { return };
            owners.insert(owner);
        }
        owners.extend(rx.try_iter());
        guards.retain(|_, child| !matches!(child.try_wait(), Ok(Some(_))));
        owners.retain(|owner| !owner.gone());
        ignored.retain(|id| !id.gone());
        for &owner in &owners {
            let mut queue = vec![(owner, 0)];
            let mut budget = 256;
            while let Some((parent, depth)) = queue.pop() {
                if budget == 0 {
                    break;
                }
                budget -= 1;
                for pid in list(parent.pid, false) {
                    let Some(b) = info(pid) else { continue };
                    if b.pbi_ppid != parent.pid as u32 {
                        continue;
                    }
                    let child = identity(&b);
                    if guards.contains_key(&child) || ignored.contains(&child) {
                        continue;
                    }
                    if checkout(&b).is_some() {
                        if !is_supervisor(pid) {
                            ignored.insert(child);
                        } else if let Ok(guard) = spawn_guard(owner, child) {
                            guards.insert(child, guard);
                        }
                    } else if depth < 8 {
                        queue.push((child, depth + 1));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn spawn_guard(owner: Id, supervisor: Id) -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .arg("guard-dev")
        .args(
            [owner, supervisor]
                .into_iter()
                .flat_map(|id| [id.pid.to_string(), id.sec.to_string(), id.usec.to_string()]),
        )
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn owned(owner: Id, supervisor: Id) -> Option<PathBuf> {
    let b = info(supervisor.pid)?;
    if identity(&b) != supervisor {
        return None;
    }
    let root = checkout(&b)?;
    if !is_supervisor(supervisor.pid) {
        return None;
    }
    let daemon = unsafe { libc::getppid() };
    if daemon <= 1 {
        return None;
    }
    let mut parent = b.pbi_ppid as i32;
    for _ in 0..10 {
        let ancestor = info(parent)?;
        if identity(&ancestor) == owner && ancestor.pbi_ppid == daemon as u32 {
            return Some(root);
        }
        parent = ancestor.pbi_ppid as i32;
    }
    None
}

fn is_supervisor(pid: i32) -> bool {
    let Some(cmd) = command(pid) else { return false };
    let mut args = cmd.split_whitespace();
    if args
        .next()
        .and_then(|s| Path::new(s).file_name())
        .is_none_or(|s| s != "bun")
    {
        return false;
    }
    match args.next() {
        Some("infra/cli.ts") => args.next() == Some("dev"),
        Some("infra/dev-supervisor.ts") => true,
        _ => false,
    }
}

#[derive(serde::Deserialize)]
struct Record {
    pid: i32,
    started: String,
}

#[derive(Default)]
struct Groups(HashMap<i32, HashSet<Id>>);

impl Groups {
    fn observe(&mut self, supervisor: Id, root: &Path) {
        if let Some(text) = read(&root.join("dev-processes"), 128 * 1024) {
            for record in text
                .lines()
                .take(2048)
                .filter_map(|line| serde_json::from_str::<Record>(line).ok())
            {
                let pid = record.pid;
                if self.0.contains_key(&pid) {
                    continue;
                }
                let Some(b) = info(pid) else { continue };
                if b.pbi_ppid != supervisor.pid as u32 || b.pbi_pgid != pid as u32 {
                    continue;
                }
                if started(b.pbi_start_tvsec).as_ref() != Some(&record.started) {
                    continue;
                }
                if info(supervisor.pid).as_ref().map(identity) != Some(supervisor) {
                    break;
                }
                self.0.insert(pid, HashSet::from([identity(&b)]));
            }
        }
        self.0.retain(|&group, members| {
            members.retain(|id| id.in_group(group));
            if members.is_empty() {
                return false;
            }
            // Retain witnesses for a wrapper that exits before its workers.
            for pid in list(group, true) {
                if let Some(b) = info(pid).filter(|b| b.pbi_pgid == group as u32) {
                    members.insert(identity(&b));
                }
            }
            true
        });
    }

    fn stop(&self) {
        let live = |group: &i32, members: &HashSet<Id>| members.iter().any(|id| id.in_group(*group));
        let signal = |sig| {
            for (group, members) in &self.0 {
                if live(group, members) {
                    unsafe {
                        libc::kill(-*group, sig);
                    }
                }
            }
        };
        signal(libc::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && self.0.iter().any(|(g, m)| live(g, m)) {
            std::thread::sleep(Duration::from_millis(100));
        }
        signal(libc::SIGKILL);
    }
}

pub fn guard() -> Option<()> {
    let mut args = std::env::args().skip(2);
    let mut parse = || {
        Some(Id {
            pid: args.next()?.parse().ok()?,
            sec: args.next()?.parse().ok()?,
            usec: args.next()?.parse().ok()?,
        })
    };
    let owner = parse()?;
    let supervisor = parse()?;
    let root = owned(owner, supervisor)?;
    let lease = containers::Lease::register(supervisor);
    let mut groups = Groups::default();
    // Let the CLI run its own shutdown first. A UI reconnect or completion
    // of a single turn leaves the SDK process (and hence the stack) alone.
    let mut deadline = None;
    while !supervisor.gone() {
        groups.observe(supervisor, &root);
        if owner.gone() && info(supervisor.pid).as_ref().map(identity) == Some(supervisor) {
            match deadline {
                None => {
                    unsafe {
                        libc::kill(supervisor.pid, libc::SIGTERM);
                    }
                    deadline = Some(Instant::now() + Duration::from_secs(15));
                }
                Some(end) if Instant::now() >= end => unsafe {
                    libc::kill(supervisor.pid, libc::SIGKILL);
                },
                _ => (),
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    groups.stop();
    if let Some(lease) = lease { lease.finish(); }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::process::ExitStatusExt;

    fn service() -> Child {
        Command::new("/bin/sleep").arg("20").process_group(0).spawn().unwrap()
    }

    fn record(pid: u32) -> String {
        let output = Command::new("/bin/ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        assert!(output.status.success());
        serde_json::json!({"pid":pid,"started":String::from_utf8(output.stdout).unwrap().trim()}).to_string()
    }

    #[test]
    fn only_registered_direct_groups_with_matching_start_times_are_stopped() {
        let supervisor = identity(&info(std::process::id() as i32).unwrap());
        let root = std::env::temp_dir().join(format!("guard-{}-{}", supervisor.pid, supervisor.usec));
        fs::create_dir(&root).unwrap();
        let ledger = root.join("dev-processes");
        let mut target = service();
        let mut shared = service();
        let mut stale = service();
        let mut other = service();
        let mut ordinary = Command::new("/bin/sleep").arg("20").spawn().unwrap();
        let bad = serde_json::json!({"pid": stale.id(), "started":"stale"});
        fs::write(
            &ledger,
            format!("{}\nbroken\n{}\n{}\n", record(target.id()), bad, record(ordinary.id())),
        )
        .unwrap();
        let mut groups = Groups::default();
        groups.observe(supervisor, &root);
        assert_eq!(groups.0.keys().copied().collect::<Vec<_>>(), [target.id() as i32]);
        // A replacement run writes a new ledger. It must not redirect cleanup.
        fs::write(&ledger, record(other.id())).unwrap();
        let mut foreign = Groups::default();
        foreign.observe(identity(&info(shared.id() as i32).unwrap()), &root);
        assert!(foreign.0.is_empty());
        // The same numeric PID with a different kernel timestamp is unrelated.
        let mut reused = identity(&info(stale.id() as i32).unwrap());
        reused.usec += 1;
        groups.0.insert(reused.pid, HashSet::from([reused]));
        let waiter = std::thread::spawn(move || target.wait().unwrap());
        groups.stop();
        for child in [&mut shared, &mut stale, &mut other, &mut ordinary] {
            assert!(child.try_wait().unwrap().is_none());
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert_eq!(waiter.join().unwrap().signal(), Some(libc::SIGTERM));
        fs::remove_file(ledger).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
