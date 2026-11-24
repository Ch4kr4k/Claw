//! Scheduled tasks while the app is closed.
//!
//! With "Run while the app is closed" on (Settings → Scheduled tasks), the
//! app installs a systemd user timer that runs `claw-desktop
//! --run-due-tasks` every minute. That run does nothing while the app is
//! open (the app runs the tasks itself); otherwise it runs each due task
//! with `claw prompt` in the task's folder, notes when it ran, and shows a
//! desktop notification with the start of the answer. Runs are logged to
//! `~/.claw/scheduled-tasks.log`.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::sessions::config_home;
use crate::store::{ScheduledTask, Store};

/// The flag the timer's service passes.
pub const RUN_DUE_FLAG: &str = "--run-due-tasks";
const UNIT: &str = "claw-scheduled-tasks";

fn pid_file() -> PathBuf {
    config_home().join("desktop.pid")
}

/// Notes that the app is open (it runs the scheduled tasks itself then).
pub fn note_app_running() {
    let _ = fs::create_dir_all(config_home());
    let _ = fs::write(pid_file(), std::process::id().to_string());
}

/// Whether a claw-desktop window is open: the pid it noted is alive and
/// still claw-desktop (a pid reused by another program doesn't count).
fn app_running() -> bool {
    let Some(pid) = fs::read_to_string(pid_file())
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
    else {
        return false;
    };
    if pid == std::process::id() {
        return false;
    }
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .is_ok_and(|name| name.trim().starts_with("claw-desktop"))
}

/// The indexes of the enabled tasks due at `now_ms`: their schedule's next
/// time after their last run (or after `fallback_since_ms` for a task that
/// never ran) has come.
#[must_use]
pub fn due_tasks(tasks: &[ScheduledTask], now_ms: u64, fallback_since_ms: u64) -> Vec<usize> {
    use chrono::TimeZone;
    let Some(now) = i64::try_from(now_ms)
        .ok()
        .and_then(|ms| chrono::Local.timestamp_millis_opt(ms).single())
    else {
        return Vec::new();
    };
    tasks
        .iter()
        .enumerate()
        .filter(|(_, task)| task.enabled)
        .filter_map(|(index, task)| {
            let schedule = runtime::scheduler::CronSchedule::parse(&task.schedule).ok()?;
            let since = task.last_run_ms.unwrap_or(fallback_since_ms);
            let since = chrono::Local
                .timestamp_millis_opt(i64::try_from(since).ok()?)
                .single()?;
            let next = schedule.next_after(&since)?;
            (next <= now).then_some(index)
        })
        .collect()
}

/// `claw-desktop --run-due-tasks`: see the module docs. Returns the exit
/// code.
pub fn run_due_tasks() -> i32 {
    if app_running() {
        return 0;
    }
    let now = crate::sessions::now_ms();
    let store = Store::load();
    // A task that never ran is due only if its time came in the last
    // minute (the timer's period), not for every past occurrence.
    let due = due_tasks(&store.tasks, now, now.saturating_sub(60_000));
    let mut failures = 0;
    for index in due {
        let task = store.tasks[index].clone();
        // Noted first, so a long run is not started again by the next tick.
        mark_ran(&task, now);
        match run_task(&task) {
            Ok(answer) => {
                log(&task, "done", &answer);
                crate::notify(
                    &format!("Scheduled task finished: {}", task.name),
                    &first_chars(&answer, 300),
                );
            }
            Err(error) => {
                failures += 1;
                log(&task, "failed", &error);
                crate::notify(&format!("Scheduled task failed: {}", task.name), &error);
            }
        }
    }
    i32::from(failures > 0)
}

/// Records the run in a freshly loaded store (the app may have changed it).
fn mark_ran(task: &ScheduledTask, now: u64) {
    let mut store = Store::load();
    if let Some(stored) = store
        .tasks
        .iter_mut()
        .find(|stored| stored.name == task.name && stored.schedule == task.schedule)
    {
        stored.last_run_ms = Some(now);
        store.save();
    }
}

/// Runs `task`'s prompt with claw in its folder; the answer text.
fn run_task(task: &ScheduledTask) -> Result<String, String> {
    let folder = if task.folder.is_dir() {
        task.folder.clone()
    } else {
        return Err(format!("folder {} does not exist", task.folder.display()));
    };
    let output = Command::new(crate::agent::claw_program())
        .args(["--output-format", "json", "prompt", &task.prompt])
        .current_dir(folder)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("could not start claw: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report = stdout
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok());
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = report
            .as_ref()
            .and_then(|value| value.get("error").and_then(|error| error.as_str()))
            .map_or_else(|| stderr.trim().to_string(), ToString::to_string);
        return Err(first_chars(&reason, 500));
    }
    Ok(report
        .and_then(|value| {
            value
                .get("message")
                .and_then(|message| message.as_str())
                .map(ToString::to_string)
        })
        .unwrap_or_default())
}

fn first_chars(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    format!("{}…", text.chars().take(max).collect::<String>())
}

fn log(task: &ScheduledTask, status: &str, detail: &str) {
    let line = format!(
        "{} {status} \"{}\": {}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        task.name,
        first_chars(detail, 500).replace('\n', " ")
    );
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config_home().join("scheduled-tasks.log"))
    {
        let _ = file.write_all(line.as_bytes());
    }
}

fn unit_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|config| config.join("systemd").join("user"))
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|error| format!("systemctl: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "systemctl --user {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// The timer's two units, for `exe`.
#[must_use]
pub fn unit_files(exe: &str) -> (String, String) {
    let service = format!(
        "[Unit]\nDescription=claw scheduled tasks (claw-desktop)\n\n[Service]\nType=oneshot\nExecStart=\"{exe}\" {RUN_DUE_FLAG}\nTimeoutStartSec=4h\n"
    );
    let timer = "[Unit]\nDescription=Run claw's scheduled tasks while the desktop app is closed\n\n[Timer]\nOnCalendar=minutely\nAccuracySec=10s\n\n[Install]\nWantedBy=timers.target\n".to_string();
    (service, timer)
}

/// Installs and starts the timer (`on`), or stops and removes it.
pub fn set_timer(on: bool) -> Result<(), String> {
    let dir = unit_dir().ok_or("no home directory")?;
    let service_path = dir.join(format!("{UNIT}.service"));
    let timer_path = dir.join(format!("{UNIT}.timer"));
    if on {
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        let (service, timer) = unit_files(&exe.display().to_string());
        fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        fs::write(&service_path, service).map_err(|error| error.to_string())?;
        fs::write(&timer_path, timer).map_err(|error| error.to_string())?;
        systemctl(&["daemon-reload"])?;
        systemctl(&["enable", "--now", &format!("{UNIT}.timer")])
    } else {
        // Already gone is fine.
        let _ = systemctl(&["disable", "--now", &format!("{UNIT}.timer")]);
        let _ = fs::remove_file(&service_path);
        let _ = fs::remove_file(&timer_path);
        systemctl(&["daemon-reload"])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn task(schedule: &str, last_run: Option<&str>) -> ScheduledTask {
        let ms = |text: &str| {
            let at = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap();
            u64::try_from(
                chrono::Local
                    .from_local_datetime(&at)
                    .unwrap()
                    .timestamp_millis(),
            )
            .unwrap()
        };
        ScheduledTask {
            name: schedule.to_string(),
            schedule: schedule.to_string(),
            prompt: "p".to_string(),
            folder: PathBuf::from("/tmp"),
            enabled: true,
            last_run_ms: last_run.map(ms),
        }
    }

    fn at(text: &str) -> u64 {
        let at = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap();
        u64::try_from(
            chrono::Local
                .from_local_datetime(&at)
                .unwrap()
                .timestamp_millis(),
        )
        .unwrap()
    }

    #[test]
    fn a_daily_task_missed_while_off_runs_once_on_the_next_tick() {
        let tasks = [task("0 9 * * *", Some("2026-11-23 09:00"))];
        let now = at("2026-11-24 10:30");
        assert_eq!(due_tasks(&tasks, now, now - 60_000), vec![0]);
        let ran = [task("0 9 * * *", Some("2026-11-24 10:30"))];
        assert!(due_tasks(&ran, now, now - 60_000).is_empty());
    }

    #[test]
    fn a_new_task_waits_for_its_time() {
        let tasks = [task("0 9 * * *", None)];
        let now = at("2026-11-24 10:30");
        assert!(due_tasks(&tasks, now, now - 60_000).is_empty());
        let nine = at("2026-11-25 09:00");
        assert_eq!(due_tasks(&tasks, nine, nine - 60_000), vec![0]);
    }

    #[test]
    fn disabled_tasks_never_run() {
        let mut off = task("* * * * *", None);
        off.enabled = false;
        let now = at("2026-11-24 10:30");
        assert!(due_tasks(&[off], now, now - 120_000).is_empty());
    }

    #[test]
    fn the_service_runs_this_binary_with_the_flag() {
        let (service, timer) = unit_files("/home/u/.local/lib/claw/claw-desktop");
        assert!(
            service.contains("ExecStart=\"/home/u/.local/lib/claw/claw-desktop\" --run-due-tasks")
        );
        assert!(timer.contains("OnCalendar=minutely"));
    }
}
