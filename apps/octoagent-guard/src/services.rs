//! Background services the guard keeps running (2026-10-03): a knowledge-base server, a local
//! embedding model - programs OctoAgent talks to over HTTP but that have no window and must be up
//! whenever OctoAgent is.
//!
//! Each is a folder `extensions\services\<name>\` with a `service.toml`:
//!
//! ```toml
//! name = "weknora"                  # default: the folder's name
//! description = "WeKnora knowledge base (MCP at http://127.0.0.1:8080/mcp/…)"
//! command = "WeKnora-lite.exe"      # relative: looked up in the folder
//! args = []
//! cwd = "."                         # relative to the folder
//! env_file = ".env.lite"            # optional KEY=VALUE lines
//! health = "http://127.0.0.1:8080/health"   # answered when it is up
//! after = ["ollama"]                # started after these
//! enabled = true
//! on_demand = true                  # started when OctoAgent first uses it, not with the guard
//! idle_stop_min = 20                # stopped after this many minutes without use (0: never)
//! [env]                             # more variables
//! NO_PROXY = "127.0.0.1,localhost"
//! ```
//!
//! The guard starts them (in `after` order) when it starts. A copy of the service's own program
//! still running (left by an earlier guard) is ended first, so the guard owns what runs; a
//! service whose health address still answers is left alone (another program, or one this
//! guard may not end). One that
//! exits is started again, at most three times in ten minutes; after that it is left stopped and
//! reported. The guard stops what it started when it quits. Output goes to
//! `logs\service-<name>.log`.
//!
//! Every service runs in one Job Object that ends its processes when the guard's handle to it
//! closes (2026-10-18): a guard that quits, crashes or is ended takes the whole tree with it (a
//! model runner a gateway started included). Before, an embedding gateway and the DeepSeek web
//! service outlived their guard and blocked the next upgrade.
//!
//! OctoAgent names the services its agent used in the last minute in each heartbeat
//! (2026-10-18): that starts an on-demand service and keeps an idle-stopping one running.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;

pub(crate) const MANIFEST: &str = "service.toml";
/// Restarts allowed within [`RESTART_WINDOW`].
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(10 * 60);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env_file: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    health: Option<String>,
    #[serde(default)]
    after: Vec<String>,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    on_demand: bool,
    #[serde(default)]
    idle_stop_min: u32,
}

fn yes() -> bool {
    true
}

/// One service as configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServiceSpec {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) cwd: PathBuf,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) health: Option<String>,
    pub(crate) after: Vec<String>,
    /// Started when first used, not with the guard.
    pub(crate) on_demand: bool,
    /// Stopped after this long without use (`None`: kept running).
    pub(crate) idle_stop: Option<Duration>,
}

/// `KEY=VALUE` lines; `#` comments, blank lines and an `export ` prefix are allowed, values may
/// be quoted.
fn read_env_file(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let l = l.strip_prefix("export ").unwrap_or(l);
            let (k, v) = l.split_once('=')?;
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(v);
            Some((k.trim().to_owned(), v.to_owned()))
        })
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

fn read_service(dir: &Path, folder: &str) -> Result<Option<ServiceSpec>, String> {
    let text = std::fs::read_to_string(dir.join(MANIFEST)).map_err(|e| format!("{MANIFEST}: {e}"))?;
    let m: Manifest =
        toml::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{MANIFEST}: {e}"))?;
    if !m.enabled {
        return Ok(None);
    }
    if m.command.trim().is_empty() {
        return Err(format!("{MANIFEST}: `command` is empty"));
    }
    let command = PathBuf::from(m.command.trim());
    let program = if command.is_relative() && dir.join(&command).is_file() {
        dir.join(&command)
    } else {
        command
    };
    let cwd = m
        .cwd
        .as_deref()
        .map_or_else(|| dir.to_path_buf(), |c| dir.join(c));
    let mut env = Vec::new();
    if let Some(file) = &m.env_file {
        let path = dir.join(file);
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{file}: {e}"))?;
        env.extend(read_env_file(&text));
    }
    env.extend(m.env);
    Ok(Some(ServiceSpec {
        name: m
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| folder.to_owned()),
        description: m.description,
        program,
        args: m.args,
        cwd,
        env,
        health: m.health.filter(|h| !h.trim().is_empty()),
        after: m.after,
        on_demand: m.on_demand,
        idle_stop: (m.idle_stop_min > 0).then(|| Duration::from_secs(u64::from(m.idle_stop_min) * 60)),
    }))
}

/// Before the services start: every service whose manifest names an environment file gets it
/// made from its template when missing (a freshly installed WeKnora has none and would never
/// start). Values already there are never changed.
pub(crate) fn prepare_all(root: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let dir = e.path();
        let Ok(text) = std::fs::read_to_string(dir.join("service.toml")) else {
            continue;
        };
        let Ok(manifest) = text.parse::<toml::Table>() else {
            continue;
        };
        let Some(env_file) = manifest.get("env_file").and_then(toml::Value::as_str) else {
            continue;
        };
        if env_file.contains(['/', '\\', ':']) || env_file.contains("..") {
            continue;
        }
        match oa_services::envfile::ensure(&dir, env_file) {
            Ok(oa_services::envfile::Outcome::Created) => {
                tracing::info!(service = %dir.display(), env_file, "environment file made from its template");
            }
            Ok(oa_services::envfile::Outcome::Merged(keys)) => {
                tracing::info!(service = %dir.display(), ?keys, "environment file completed from a newer template");
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(service = %dir.display(), "environment file not made: {e}"),
        }
    }
}
/// The enabled services under `root` in start order (`after` first, then by name), and the
/// folders that could not be used and why.
pub(crate) fn services_in(root: &Path) -> (Vec<ServiceSpec>, Vec<String>) {
    let mut found = Vec::new();
    let mut problems = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return (found, problems);
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || !dir.join(MANIFEST).is_file() {
            continue;
        }
        let folder = entry.file_name().to_string_lossy().into_owned();
        match read_service(&dir, &folder) {
            Ok(Some(spec)) => found.push(spec),
            Ok(None) => {}
            Err(e) => problems.push(format!("{}: {e}", dir.display())),
        }
    }
    found.sort_by_key(|s| s.name.to_lowercase());
    match start_order(&found) {
        Ok(order) => (order.into_iter().map(|i| found[i].clone()).collect(), problems),
        Err(e) => {
            problems.push(e);
            (found, problems)
        }
    }
}

/// Indices of `specs` so that every service comes after those it names in `after` (names that
/// are not services are ignored). A cycle is an error.
fn start_order(specs: &[ServiceSpec]) -> Result<Vec<usize>, String> {
    let index = |name: &str| specs.iter().position(|s| s.name.eq_ignore_ascii_case(name));
    let mut order = Vec::with_capacity(specs.len());
    // 0 = not visited, 1 = on the current path, 2 = placed.
    let mut state = vec![0u8; specs.len()];
    fn visit(
        i: usize,
        specs: &[ServiceSpec],
        index: &dyn Fn(&str) -> Option<usize>,
        state: &mut [u8],
        order: &mut Vec<usize>,
    ) -> Result<(), String> {
        match state[i] {
            2 => return Ok(()),
            1 => return Err(format!("services wait for each other: {}", specs[i].name)),
            _ => {}
        }
        state[i] = 1;
        for dep in &specs[i].after {
            if let Some(d) = index(dep) {
                visit(d, specs, index, state, order)?;
            }
        }
        state[i] = 2;
        order.push(i);
        Ok(())
    }
    for i in 0..specs.len() {
        visit(i, specs, &index, &mut state, &mut order)?;
    }
    Ok(order)
}

/// What became of a service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Started by the guard and running.
    Running,
    /// Its health address already answered: someone else runs it.
    External,
    /// Exited too often; left stopped.
    GaveUp,
    /// Could not be started at all.
    Failed,
    /// Not running until it is needed (on demand, or stopped as idle).
    Waiting,
}

/// Something to tell the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Restarted(String),
    GaveUp(String),
    StartFailed { name: String, why: String },
}

struct Managed {
    spec: ServiceSpec,
    child: Option<std::process::Child>,
    restarts: VecDeque<Instant>,
    state: State,
    /// Health checks in a row an external service did not answer.
    missed: u8,
    /// Last time OctoAgent used it (or it was started).
    used: Instant,
}

/// Unanswered health checks after which the guard starts an external service itself.
const EXTERNAL_MISSES: u8 = 2;

/// The running services of one guard.
pub(crate) struct Services {
    managed: Vec<Managed>,
    logs_dir: PathBuf,
    /// Dropped after `Drop::drop` has stopped the services; ends whatever is left.
    job: Option<crate::win::Job>,
}

/// Whether the health address of `spec` answers (a service without one: unknown, `None`).
pub(crate) fn healthy(spec: &ServiceSpec) -> Option<bool> {
    spec.health
        .as_deref()
        .and_then(|h| oa_core::probe::answers(h, HEALTH_TIMEOUT))
}

impl Services {
    /// Start every service of `root` that is not already up.
    pub(crate) fn start(root: &Path, logs_dir: &Path) -> (Services, Vec<Event>, Vec<String>) {
        let (specs, problems) = services_in(root);
        let mut services = Services {
            managed: Vec::new(),
            logs_dir: logs_dir.to_path_buf(),
            job: crate::win::Job::new()
                .inspect_err(|e| tracing::warn!("no job for the services; they may outlive the guard: {e}"))
                .ok(),
        };
        let mut events = Vec::new();
        for spec in specs {
            let mut m = Managed {
                spec,
                child: None,
                restarts: VecDeque::new(),
                state: State::Running,
                missed: 0,
                used: Instant::now(),
            };
            end_leftovers(&m.spec);
            if healthy(&m.spec) == Some(true) {
                tracing::info!(service = %m.spec.name, "already running; left alone");
                m.state = State::External;
            } else if m.spec.on_demand {
                tracing::info!(service = %m.spec.name, "started when it is needed");
                m.state = State::Waiting;
            } else {
                match services.spawn(&m.spec) {
                    Ok(child) => {
                        tracing::info!(service = %m.spec.name, pid = child.id(), "service started");
                        m.child = Some(child);
                    }
                    Err(why) => {
                        tracing::warn!(service = %m.spec.name, "service could not be started: {why}");
                        m.state = State::Failed;
                        events.push(Event::StartFailed {
                            name: m.spec.name.clone(),
                            why,
                        });
                    }
                }
            }
            services.managed.push(m);
        }
        (services, events, problems)
    }

    fn spawn(&self, spec: &ServiceSpec) -> Result<std::process::Child, String> {
        use std::os::windows::process::CommandExt;
        let _ = std::fs::create_dir_all(&self.logs_dir);
        let log_path = self.logs_dir.join(format!("service-{}.log", spec.name));
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| format!("{}: {e}", log_path.display()))?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        std::process::Command::new(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(std::process::Stdio::null())
            .stdout(log)
            .stderr(err)
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .map_err(|e| format!("{}: {e}", spec.program.display()))
            .inspect(|child| {
                if let Some(job) = &self.job
                    && let Err(e) = job.assign(child)
                {
                    tracing::warn!(service = %spec.name, "not in the services' job: {e}");
                }
            })
    }

    /// Restart services that exited (call every few seconds). A service someone else started (one
    /// that was already running, e.g. left by the guard before an upgrade) is taken over once it
    /// stops answering.
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        for i in 0..self.managed.len() {
            if self.managed[i].state == State::Waiting {
                continue;
            }
            if self.managed[i].state == State::Running
                && self.managed[i].child.is_some()
                && let Some(idle) = self.managed[i].spec.idle_stop
                && now.saturating_duration_since(self.managed[i].used) >= idle
            {
                let m = &mut self.managed[i];
                if let Some(mut child) = m.child.take() {
                    kill_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                }
                m.state = State::Waiting;
                tracing::info!(service = %m.spec.name, "stopped after being idle");
                continue;
            }
            if self.managed[i].state == State::External {
                if healthy(&self.managed[i].spec) == Some(false) {
                    self.managed[i].missed += 1;
                } else {
                    self.managed[i].missed = 0;
                }
                if self.managed[i].missed < EXTERNAL_MISSES {
                    continue;
                }
                let spec = self.managed[i].spec.clone();
                tracing::warn!(service = %spec.name, "the running service stopped answering; starting it");
                self.managed[i].missed = 0;
                match self.spawn(&spec) {
                    Ok(child) => {
                        self.managed[i].child = Some(child);
                        self.managed[i].state = State::Running;
                        events.push(Event::Restarted(spec.name));
                    }
                    Err(why) => {
                        self.managed[i].state = State::Failed;
                        events.push(Event::StartFailed { name: spec.name, why });
                    }
                }
                continue;
            }
            let exited = match self.managed[i].child.as_mut().map(std::process::Child::try_wait) {
                Some(Ok(Some(status))) => Some(status.to_string()),
                Some(Err(e)) => Some(e.to_string()),
                _ => None,
            };
            let Some(how) = exited else { continue };
            let name = self.managed[i].spec.name.clone();
            tracing::warn!(service = %name, how, "service exited");
            self.managed[i].child = None;
            let restarts = &mut self.managed[i].restarts;
            while restarts
                .front()
                .is_some_and(|t| now.duration_since(*t) > RESTART_WINDOW)
            {
                restarts.pop_front();
            }
            if restarts.len() >= MAX_RESTARTS {
                self.managed[i].state = State::GaveUp;
                events.push(Event::GaveUp(name));
                continue;
            }
            restarts.push_back(now);
            let spec = self.managed[i].spec.clone();
            match self.spawn(&spec) {
                Ok(child) => {
                    self.managed[i].child = Some(child);
                    events.push(Event::Restarted(name));
                }
                Err(why) => {
                    self.managed[i].state = State::Failed;
                    events.push(Event::StartFailed { name, why });
                }
            }
        }
        events
    }

    /// OctoAgent uses the service `name` (case-insensitive; other names are ignored): start it if
    /// it waits to be needed, and count it as used.
    pub(crate) fn want(&mut self, name: &str, now: Instant) -> Vec<Event> {
        let Some(i) = self
            .managed
            .iter()
            .position(|m| m.spec.name.eq_ignore_ascii_case(name))
        else {
            return Vec::new();
        };
        self.managed[i].used = now;
        if self.managed[i].state != State::Waiting {
            return Vec::new();
        }
        let spec = self.managed[i].spec.clone();
        if healthy(&spec) == Some(true) {
            self.managed[i].state = State::External;
            return Vec::new();
        }
        match self.spawn(&spec) {
            Ok(child) => {
                tracing::info!(service = %spec.name, pid = child.id(), "service started on demand");
                self.managed[i].child = Some(child);
                self.managed[i].restarts.clear();
                self.managed[i].state = State::Running;
                Vec::new()
            }
            Err(why) => {
                self.managed[i].state = State::Failed;
                vec![Event::StartFailed { name: spec.name, why }]
            }
        }
    }

    /// Stop what the guard started, with the processes they started (a model runner).
    pub(crate) fn stop_all(&mut self) {
        for m in self.managed.iter_mut().rev() {
            if let Some(mut child) = m.child.take() {
                let pid = child.id();
                kill_tree(pid);
                let _ = child.kill();
                let _ = child.wait();
                tracing::info!(service = %m.spec.name, pid, "service stopped");
            }
        }
    }

    /// Name and state of each service.
    pub(crate) fn states(&self) -> Vec<(String, State)> {
        self.managed
            .iter()
            .map(|m| (m.spec.name.clone(), m.state))
            .collect()
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        self.stop_all();
    }
}

/// End processes running `spec`'s own program (an absolute path in its folder): what an earlier
/// guard left behind. One this guard may not end (started as administrator) stays and is then
/// treated as started by someone else.
fn end_leftovers(spec: &ServiceSpec) {
    if !spec.program.is_absolute() {
        return;
    }
    let pids = crate::win::pids_running(&spec.program);
    if pids.is_empty() {
        return;
    }
    for &pid in &pids {
        kill_tree(pid);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while !crate::win::pids_running(&spec.program).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let left = crate::win::pids_running(&spec.program);
    tracing::info!(service = %spec.name, ?pids, ?left, "ended what an earlier guard left running");
}

fn kill_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oa-services-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dir");
        d
    }

    /// A copy of the service's program left running by an earlier guard is ended, the guard
    /// starts its own, and that one ends with the guard's job.
    #[test]
    fn a_leftover_is_ended_and_the_new_service_ends_with_the_job() {
        let root = dir("leftover");
        write(
            &root,
            "svc",
            "command = \"leftover-ping.exe\"\nargs = [\"-n\", \"60\", \"127.0.0.1\"]\n",
        );
        let program = root.join("svc").join("leftover-ping.exe");
        let system =
            std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        std::fs::copy(system.join("System32").join("PING.EXE"), &program).expect("copy ping");
        // CREATE_NO_WINDOW, as the guard starts services: with Windows Terminal as the console
        // host a new console opens a tab, which shows an error when the process is ended.
        let mut old = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new(&program)
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .creation_flags(0x0800_0000)
                .spawn()
        }
        .expect("leftover");
        let (mut services, _, problems) = Services::start(&root, &root.join("logs"));
        assert!(problems.is_empty(), "{problems:?}");
        assert!(old.try_wait().expect("wait").is_some(), "the leftover was ended");
        let running = crate::win::pids_running(&program);
        assert_eq!(running.len(), 1, "the guard's own copy runs: {running:?}");
        // The guard going away closes the job: its service ends with it.
        drop(services.job.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !crate::win::pids_running(&program).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            crate::win::pids_running(&program).is_empty(),
            "the service ended with the job"
        );
        drop(services);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn write(root: &Path, folder: &str, manifest: &str) {
        let d = root.join(folder);
        std::fs::create_dir_all(&d).expect("dir");
        std::fs::write(d.join(MANIFEST), manifest).expect("manifest");
    }

    #[test]
    fn manifests_are_read_in_dependency_order_with_their_environment() {
        let root = dir("read");
        write(
            &root,
            "weknora",
            "command = \"WeKnora-lite.exe\"\nafter = [\"ollama\", \"missing\"]\nenv_file = \".env\"\nhealth = \"http://127.0.0.1:8080/health\"\n[env]\nB = \"2\"\n",
        );
        std::fs::write(
            root.join("weknora").join(".env"),
            "# comment\nA=1\nexport DB_PATH=\"./data/x.db\"\n\nJWT_SECRET='s'\n",
        )
        .expect("env");
        std::fs::write(root.join("weknora").join("WeKnora-lite.exe"), b"").expect("program");
        write(&root, "ollama", "command = \"ollama.exe\"\nargs = [\"serve\"]\n");
        write(&root, "off", "command = \"x.exe\"\nenabled = false\n");
        write(&root, "broken", "command = \n");
        let (specs, problems) = services_in(&root);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["ollama", "weknora"],
            "ollama first; the switched-off one left out"
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        let w = &specs[1];
        assert!(w.program.is_absolute() && w.program.ends_with("WeKnora-lite.exe"));
        assert_eq!(w.cwd, root.join("weknora"));
        assert_eq!(
            w.env,
            vec![
                ("A".to_owned(), "1".to_owned()),
                ("DB_PATH".to_owned(), "./data/x.db".to_owned()),
                ("JWT_SECRET".to_owned(), "s".to_owned()),
                ("B".to_owned(), "2".to_owned()),
            ]
        );
        assert_eq!(
            specs[0].program,
            PathBuf::from("ollama.exe"),
            "not in the folder: from PATH"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn services_waiting_for_each_other_are_reported() {
        let spec = |name: &str, after: &str| ServiceSpec {
            name: name.into(),
            description: String::new(),
            program: "x".into(),
            args: Vec::new(),
            cwd: ".".into(),
            env: Vec::new(),
            health: None,
            after: vec![after.into()],
            on_demand: false,
            idle_stop: None,
        };
        assert!(start_order(&[spec("a", "b"), spec("b", "a")]).is_err());
        assert_eq!(start_order(&[spec("a", "b"), spec("b", "c")]), Ok(vec![1, 0]));
    }

    #[test]
    fn a_service_that_exits_is_started_again_then_given_up() {
        let root = dir("restart");
        let logs = root.join("logs");
        // `cmd /c exit 3` ends at once, every time.
        write(
            &root,
            "flaky",
            "command = \"cmd.exe\"\nargs = [\"/c\", \"exit\", \"3\"]\n",
        );
        let (mut services, events, problems) = Services::start(&root, &logs);
        assert!(
            events.is_empty() && problems.is_empty(),
            "{events:?} {problems:?}"
        );
        let t0 = Instant::now();
        let mut seen = Vec::new();
        for i in 0..40u64 {
            std::thread::sleep(Duration::from_millis(150));
            seen.extend(services.tick(t0 + Duration::from_secs(i)));
            if seen.contains(&Event::GaveUp("flaky".into())) {
                break;
            }
        }
        let restarted = seen.iter().filter(|e| matches!(e, Event::Restarted(_))).count();
        assert_eq!(restarted, MAX_RESTARTS, "{seen:?}");
        assert!(seen.contains(&Event::GaveUp("flaky".into())), "{seen:?}");
        assert_eq!(services.states(), vec![("flaky".to_owned(), State::GaveUp)]);
        assert!(logs.join("service-flaky.log").is_file());
        drop(services);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_on_demand_service_starts_when_used_and_stops_when_idle() {
        let root = dir("on-demand");
        // `ping -n 60` keeps running for a minute.
        write(
            &root,
            "kb",
            "command = \"ping.exe\"\nargs = [\"-n\", \"60\", \"127.0.0.1\"]\non_demand = true\nidle_stop_min = 20\n",
        );
        let (mut services, events, _) = Services::start(&root, &root.join("logs"));
        assert!(events.is_empty(), "{events:?}");
        assert_eq!(services.states(), vec![("kb".to_owned(), State::Waiting)]);
        let t0 = Instant::now();
        assert!(services.tick(t0).is_empty());
        assert!(services.want("other", t0).is_empty(), "not a service");
        assert!(services.want("KB", t0).is_empty());
        assert_eq!(services.states(), vec![("kb".to_owned(), State::Running)]);
        // Used again after 15 minutes: still running at 30.
        services.want("kb", t0 + Duration::from_secs(15 * 60));
        assert!(services.tick(t0 + Duration::from_secs(30 * 60)).is_empty());
        assert_eq!(services.states(), vec![("kb".to_owned(), State::Running)]);
        // 20 minutes after the last use it is stopped, and started again when used.
        assert!(services.tick(t0 + Duration::from_secs(35 * 60)).is_empty());
        assert_eq!(services.states(), vec![("kb".to_owned(), State::Waiting)]);
        services.want("kb", t0 + Duration::from_secs(36 * 60));
        assert_eq!(services.states(), vec![("kb".to_owned(), State::Running)]);
        drop(services);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_service_that_already_answers_is_left_alone_until_it_stops() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
            }
        });
        let root = dir("external");
        write(
            &root,
            "up",
            &format!(
                "command = \"definitely-not-a-program.exe\"\nhealth = \"http://127.0.0.1:{port}/health\"\n"
            ),
        );
        let (mut services, events, _) = Services::start(&root, &root.join("logs"));
        assert!(events.is_empty(), "{events:?}");
        assert_eq!(services.states(), vec![("up".to_owned(), State::External)]);
        // The program behind the address goes away: after two unanswered checks the guard starts
        // the service itself (here a program that does not exist, so that fails visibly).
        server.join().expect("server");
        let now = Instant::now();
        assert!(services.tick(now).is_empty(), "one miss is not enough");
        let events = services.tick(now);
        assert!(
            matches!(events.as_slice(), [Event::StartFailed { name, .. }] if name == "up"),
            "{events:?}"
        );
        assert_eq!(services.states(), vec![("up".to_owned(), State::Failed)]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
