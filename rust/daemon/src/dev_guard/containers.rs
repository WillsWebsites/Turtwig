//! Podman owns the guest processes, so killing the local CLI cannot reap them.
//! Only a witnessed Labs supervisor receives a lease. Serialize admission across
//! concurrent worktrees, but leave ordinary Podman and shared services alone.
use super::{checkout, identity, info, Id};
use crate::util;
use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const CONNECTION: &str = "podman-machine-default-root";
const MAX_RUNNING: usize = 6;
// Suspension frees CPU but the guest keeps its working set.
const MAX_RESIDENT: usize = 10;

fn cache() -> PathBuf {
    util::home().join("Library/Caches/Turtwig/stack-guards")
}

fn key(id: Id) -> String {
    format!("{}-{}-{}", id.pid, id.sec, id.usec)
}

fn options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    opts
}

fn lock(dir: &Path, deadline: Instant) -> Result<File> {
    let file = options().create(true).open(dir.join("admission.lock"))?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(err) => return Err(err.into()),
        }
    }
}

fn podman(args: &[&str], seconds: u64) -> Result<String> {
    let mut argv = vec!["--connection", CONNECTION];
    argv.extend_from_slice(args);
    let out = util::run("podman", &argv, &[], None, Duration::from_secs(seconds));
    ensure!(out.ok, "Podman {} failed: {}", args[0], out.stderr.trim());
    Ok(out.stdout)
}

pub(super) struct Lease {
    path: PathBuf,
    label: String,
}

impl Lease {
    fn for_id(id: Id) -> Self {
        Self {
            path: cache().join(key(id)),
            label: format!("io.turtwig.stack={}", key(id)),
        }
    }

    pub(super) fn register(id: Id) -> Option<Self> {
        let lease = Self::for_id(id);
        fs::create_dir_all(cache()).ok()?;
        options().create_new(true).open(&lease.path).ok()?;
        Some(lease)
    }

    fn revoke(&self) -> Result<bool> {
        // Wait for any in-flight create to finish before listing. A waiting
        // launch rechecks the lease under the same lock before it may proceed.
        let _guard = lock(&cache(), Instant::now() + Duration::from_secs(40))?;
        let used = self.path.metadata()?.len() > 0;
        fs::remove_file(&self.path)?;
        Ok(used)
    }

    pub(super) fn finish(self) {
        let stop = || -> Result<()> {
            let filter = format!("label={}", self.label);
            let list = podman(
                &[
                    "ps",
                    "-a",
                    "--no-trunc",
                    "--filter",
                    &filter,
                    "--format",
                    "{{.ID}} {{.State}}",
                ],
                10,
            )?;
            stop_owned(&list, |args| podman(args, 25).map(|_| ()))
        };
        match self.revoke() {
            Ok(false) => (),
            Ok(true) => {
                for retry in 0..3 {
                    if stop().is_ok() {
                        return;
                    }
                    if retry < 2 {
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
                eprintln!("Could not stop Labs containers for {}", self.label);
            }
            Err(err) => eprintln!("Could not revoke {}: {err}", self.label),
        }
    }
}

// The list is already scoped to the revoked supervisor lease. On macOS
// a direct stop of a paused machine can fail with "container state improper".
// Resume one at a time only for shutdown, restoring pause if shutdown fails.
fn stop_owned(list: &str, mut run: impl FnMut(&[&str]) -> Result<()>) -> Result<()> {
    let mut ordinary = vec!["stop", "--time", "5"];
    let mut paused = Vec::new();
    for line in list.lines() {
        let Some((id, state)) = line.split_once(' ') else {
            continue;
        };
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        match state {
            "paused" => paused.push(id),
            "running" | "created" | "configured" => ordinary.push(id),
            _ => {}
        }
    }
    let mut result = if ordinary.len() > 3 {
        run(&ordinary)
    } else {
        Ok(())
    };
    for id in paused {
        if let Err(e) = run(&["unpause", id]) {
            result = Err(e);
            continue;
        }
        if let Err(e) = run(&["stop", "--time", "5", id]) {
            let _ = run(&["pause", id]);
            result = Err(e);
        }
    }
    result
}

fn sandbox(name: &str) -> bool {
    name.strip_prefix("mvm-")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn operation<'a>(args: &'a [&str]) -> Option<(&'a str, bool)> {
    match args {
        ["--connection", CONNECTION, "unpause", name] if sandbox(name) => Some((name, false)),
        ["--connection", CONNECTION, "run", "-d", "--name", name, opts @ .., image]
            if sandbox(name)
                && image.starts_with("localhost/redo-machine-microvm:")
                && opts.windows(2).any(|w| w == ["--label", "redo.microvm=1"]) =>
        {
            Some((name, true))
        }
        _ => None,
    }
}

fn fits(list: &str, name: &str, create: bool) -> bool {
    let mut running = 0;
    let mut resident = 0;
    for row in list.lines() {
        match row.split_once(' ') {
            Some((n, "running")) if !create && n == name => return true,
            Some((_, "running" | "created" | "configured" | "stopping")) => {
                running += 1;
                resident += 1;
            }
            Some((_, "paused")) => resident += 1,
            _ => (),
        }
    }
    running < MAX_RUNNING && (!create || resident < MAX_RESIDENT)
}

fn ancestor() -> Option<Id> {
    let mut pid = unsafe { libc::getppid() };
    for _ in 0..10 {
        let b = info(pid)?;
        if checkout(&b).is_some() {
            return Some(identity(&b));
        }
        pid = b.pbi_ppid as i32;
    }
    None
}

pub(crate) fn launch() -> Result<()> {
    let argv: Vec<_> = std::env::args_os().skip(2).collect();
    let pass = || Command::new("podman").args(&argv).exec();
    let Some(args) = argv.iter().map(|s| s.to_str()).collect::<Option<Vec<_>>>() else {
        return Err(pass().into());
    };
    let Some((name, create)) = operation(&args) else {
        return Err(pass().into());
    };
    let Some(id) = ancestor() else {
        return Err(pass().into());
    };
    let lease = Lease::for_id(id);
    // The background observer discovers new stacks once a second.
    for _ in 0..30 {
        if lease.path.is_file() || id.gone() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    // A full pool can have dozens of callers. Share negative answers briefly
    // across them, never a positive slot. Resumes may fit while creates cannot.
    let busy = cache().join(if create { "create.busy" } else { "resume.busy" });
    let label = lease.label.as_str();
    let mut command = args[2..].to_vec();
    if create {
        command.splice(1..1, ["--label", label]);
    }
    loop {
        if Instant::now() >= deadline {
            bail!("Labs sandbox limit reached ({MAX_RUNNING} running, {MAX_RESIDENT} including paused). Retry when a sandbox finishes.");
        }
        let guard = lock(&cache(), deadline)?;
        ensure!(
            !id.gone() && lease.path.is_file(),
            "Labs development session ended or is not supervised"
        );
        if busy
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(1))
        {
            drop(guard);
            std::thread::sleep(Duration::from_millis(500 + std::process::id() as u64 % 500));
            continue;
        }
        let list = podman(
            &[
                "ps",
                "-a",
                "--filter",
                "label=redo.microvm=1",
                "--format",
                "{{.Names}} {{.State}}",
            ],
            8,
        )?;
        if fits(&list, name, create) {
            ensure!(!id.gone(), "Labs development session ended");
            if create {
                options()
                    .open(&lease.path)
                    .context("Labs session closed")?
                    .set_len(1)?;
            }
            let out = podman(&command, 25)?;
            print!("{out}");
            return Ok(());
        }
        if let Ok(file) = options().create(true).open(&busy) {
            let _ = file.set_modified(std::time::SystemTime::now());
        }
        drop(guard);
        std::thread::sleep(Duration::from_millis(
            1200 + std::process::id() as u64 % 800,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const NAME: &str = "mvm-0123456789abcdef0123456789abcdef";

    #[test]
    fn only_the_labs_local_engine_command_is_gated() {
        let mut args = [
            "--connection",
            CONNECTION,
            "run",
            "-d",
            "--name",
            NAME,
            "--label",
            "redo.microvm=1",
            "localhost/redo-machine-microvm:test",
        ];
        assert_eq!(operation(&args), Some((NAME, true)));
        assert_eq!(
            operation(&["--connection", CONNECTION, "unpause", NAME]),
            Some((NAME, false))
        );
        args[1] = "remote";
        assert!(operation(&args).is_none());
        args[1] = CONNECTION;
        args[7] = "other=1";
        assert!(operation(&args).is_none());
        args[7] = "redo.microvm=1";
        args[8] = "docker.io/gotenberg/gotenberg:8";
        assert!(operation(&args).is_none());
    }

    #[test]
    fn bounded_bursts_count_paused_memory_and_allow_progress() {
        let full = "a running\n".repeat(MAX_RUNNING);
        assert!(!fits(&full, NAME, true));
        assert!(!fits(&full, NAME, false));
        assert!(fits(&full, "a", false));
        let idle = "b paused\n".repeat(MAX_RESIDENT);
        assert!(!fits(&idle, NAME, true));
        assert!(fits(&idle, "b", false));
        assert!(fits("c exited\n", NAME, true));
        assert!(fits(&"a running\n".repeat(MAX_RUNNING - 1), NAME, true));
    }

    #[test]
    fn failed_stop_restores_pause_and_still_handles_other_machines() {
        let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let rows = format!("{a} paused\n{b} running\n{c} paused\n");
        let mut calls = vec![];
        let result = stop_owned(&rows, |args| {
            calls.push(args.join(" "));
            if args[0] == "stop" && args.last() == Some(&a.as_str()) {
                bail!("busy");
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(
            calls,
            [
                format!("stop --time 5 {b}"),
                format!("unpause {a}"),
                format!("stop --time 5 {a}"),
                format!("pause {a}"),
                format!("unpause {c}"),
                format!("stop --time 5 {c}")
            ]
        );
    }

    #[test]
    fn cleanup_uses_full_container_ids_and_isolates_pid_reuse() {
        let id = "a".repeat(64);
        let list = format!(
            "{id} paused\n{} exited\nmvm-something running\n--all running\n",
            "b".repeat(64)
        );
        let mut calls = vec![];
        stop_owned(&list, |args| {
            calls.push(args.join(" "));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            calls,
            [format!("unpause {id}"), format!("stop --time 5 {id}")]
        );
        let old = Id {
            pid: 123,
            sec: 123,
            usec: 456,
        };
        assert_ne!(key(old), key(Id { usec: 457, ..old }));
    }
}
