//! `forge schedule` — register/list/remove recurring tasks that fire `forge run` via a native OS
//! timer (systemd `--user` on Linux, launchd on macOS, Task Scheduler on Windows). Headless analog
//! to `/loop`/`/goal`: there is no long-lived Forge process — the OS scheduler drives each tick by
//! re-invoking the `forge` binary, exactly like a cron job.

use anyhow::{Context, Result};

use crate::*;

pub(crate) fn schedule_cmd(cmd: Option<ScheduleCmd>) -> Result<()> {
    match cmd {
        None | Some(ScheduleCmd::List) => list_schedules_cmd(),
        Some(ScheduleCmd::Add {
            task,
            every,
            at,
            cron,
            mode,
            model,
            tz,
            max_runtime,
            max_runs,
            retries,
            stop_on_error,
            stop_when,
            skip_missed,
        }) => {
            let policy = forge_store::SchedulePolicy {
                tz: tz.filter(|tz| !tz.trim().is_empty()),
                max_runtime_secs: max_runtime.map(|minutes| minutes.saturating_mul(60)),
                max_iterations: max_runs,
                retries: retries.clamp(0, 5),
                stop_on_error,
                stop_when: stop_when.filter(|text| !text.trim().is_empty()),
                misfire: if skip_missed { "skip" } else { "run" }.to_string(),
                ..Default::default()
            };
            add_schedule_cmd(task.join(" "), every, at, cron, mode, model, policy)
        }
        Some(ScheduleCmd::Run { id }) => tick::tick_cmd(&id, true),
        Some(ScheduleCmd::History { id, limit }) => history_cmd(id.as_deref(), limit),
        Some(ScheduleCmd::Remove { id }) => remove_schedule_cmd(&id),
        Some(ScheduleCmd::Tick { id, manual }) => tick::tick_cmd(&id, manual),
    }
}

// ---------------------------------------------------------------------------
// Schedule spec — a small enum instead of a full cron parser. `Every`/`Daily` cover the common
// cases and render per-OS below; `Cron` carries a calendar expression in one of two dialects:
// standard 5-field POSIX cron (`0 6 * * 1`), which is translated to each OS's native trigger by
// [`parse_posix_cron`] + the `cron_to_*` renderers, or — when the string is not valid POSIX cron —
// systemd's own `OnCalendar=` grammar (`Mon *-*-* 06:00:00`), passed through verbatim as it always
// was. The pass-through is what keeps schedules created before the translator existed working.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ScheduleSpec {
    Every(std::time::Duration),
    Daily { hour: u32, minute: u32 },
    Cron(String),
}

impl ScheduleSpec {
    /// Serialize to the `schedule.cron` column's TEXT format.
    pub(crate) fn to_stored(&self) -> String {
        match self {
            ScheduleSpec::Every(d) => format!("every:{}", d.as_secs()),
            ScheduleSpec::Daily { hour, minute } => format!("daily:{hour:02}:{minute:02}"),
            ScheduleSpec::Cron(expr) => format!("cron:{expr}"),
        }
    }

    /// Parse the `schedule.cron` column back into a spec (round-trips with [`Self::to_stored`]).
    pub(crate) fn from_stored(s: &str) -> Option<Self> {
        if let Some(rest) = s.strip_prefix("every:") {
            return rest
                .parse::<u64>()
                .ok()
                .map(|secs| ScheduleSpec::Every(std::time::Duration::from_secs(secs)));
        }
        if let Some(rest) = s.strip_prefix("daily:") {
            let (h, m) = rest.split_once(':')?;
            return Some(ScheduleSpec::Daily {
                hour: h.parse().ok()?,
                minute: m.parse().ok()?,
            });
        }
        s.strip_prefix("cron:")
            .map(|expr| ScheduleSpec::Cron(expr.to_string()))
    }

    /// Human summary for `add`'s confirmation line and `list`.
    ///
    /// `Cron` names the dialect that was actually recognised, because the two behave differently:
    /// a POSIX expression is translated to a native trigger (and the desktop can compute a real
    /// "next run" from it), while an OnCalendar string is handed to systemd untouched and is not
    /// installable on macOS/Windows at all. Labelling both "cron" would hide that.
    pub(crate) fn describe(&self) -> String {
        match self {
            ScheduleSpec::Every(d) => format!("every {}", fmt_duration_human(*d)),
            ScheduleSpec::Daily { hour, minute } => format!("daily at {hour:02}:{minute:02}"),
            ScheduleSpec::Cron(expr) if parse_posix_cron(expr).is_some() => {
                format!("cron `{expr}`")
            }
            ScheduleSpec::Cron(expr) => format!("OnCalendar `{expr}`"),
        }
    }
}

const MIN_EVERY_SECS: u64 = 60;

/// Parse `--every` shorthand: `<N><unit>` with unit s/m/h/d (e.g. `30m`, `1h`, `1d`).
pub(crate) fn parse_every(spec: &str) -> Result<std::time::Duration> {
    let trimmed = spec.trim();
    let bad =
        || anyhow::anyhow!("invalid --every value '{spec}' — expected e.g. `30m`, `1h`, `1d`");
    if trimmed.len() < 2 {
        return Err(bad());
    }
    let unit_at = trimmed.char_indices().next_back().map_or(0, |(at, _)| at);
    let (num, unit) = trimmed.split_at(unit_at);
    let n: u64 = num.parse().map_err(|_| bad())?;
    let secs = match unit {
        "s" => Some(n),
        "m" => n.checked_mul(60),
        "h" => n.checked_mul(3600),
        "d" => n.checked_mul(86_400),
        _ => return Err(bad()),
    }
    .ok_or_else(bad)?;
    if secs < MIN_EVERY_SECS {
        anyhow::bail!("--every must be at least {MIN_EVERY_SECS}s (got '{spec}')");
    }
    Ok(std::time::Duration::from_secs(secs))
}

/// Parse `--at "HH:MM"` into a 24h hour/minute pair.
pub(crate) fn parse_at(spec: &str) -> Result<(u32, u32)> {
    let (h, m) = spec
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("--at must be HH:MM, got '{spec}'"))?;
    let hour: u32 = h
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid hour in --at '{spec}'"))?;
    let minute: u32 = m
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid minute in --at '{spec}'"))?;
    if hour > 23 || minute > 59 {
        anyhow::bail!("--at '{spec}' is out of range (00:00–23:59)");
    }
    Ok((hour, minute))
}

fn fmt_duration_human(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    if secs > 0 && secs.is_multiple_of(86_400) {
        format!("{}d", secs / 86_400)
    } else if secs > 0 && secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs > 0 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

// ---------------------------------------------------------------------------
// forge schedule add / list / remove
// ---------------------------------------------------------------------------

fn add_schedule_cmd(
    task: String,
    every: Option<String>,
    at: Option<String>,
    cron: Option<String>,
    mode: Option<String>,
    model: Option<String>,
    policy: forge_store::SchedulePolicy,
) -> Result<()> {
    if task.trim().is_empty() {
        anyhow::bail!("empty task — usage: forge schedule add \"<task>\" --every 30m");
    }
    if let Some(m) = mode.as_deref() {
        if <crate::cli::args::Mode as clap::ValueEnum>::from_str(m, true).is_err() {
            anyhow::bail!(
                "unknown --mode `{m}`; expected default, accept-edits, bypass, plan or auto"
            );
        }
    }
    let spec = match (every, at, cron) {
        (Some(e), None, None) => ScheduleSpec::Every(parse_every(&e)?),
        (None, Some(a), None) => {
            let (hour, minute) = parse_at(&a)?;
            ScheduleSpec::Daily { hour, minute }
        }
        (None, None, Some(c)) => ScheduleSpec::Cron(c),
        (None, None, None) => {
            anyhow::bail!("pass one of --every / --at / --cron, e.g. `--every 30m`")
        }
        _ => unreachable!("clap's conflicts_with_all rules out combining --every/--at/--cron"),
    };

    let cwd = std::env::current_dir().context("resolving current directory")?;
    let cwd = cwd.to_string_lossy().to_string();
    let forge_exe = std::env::current_exe()
        .context("resolving the forge binary path")?
        .to_string_lossy()
        .to_string();

    let store = open_store()?;
    let id = forge_types::new_id();
    store
        .add_schedule(
            &id,
            &task,
            &cwd,
            mode.as_deref(),
            model.as_deref(),
            &spec.to_stored(),
        )
        .context("persisting schedule")?;
    store
        .set_schedule_policy(&id, &policy)
        .context("persisting schedule policy")?;

    // Install the OS timer only after the row lands — on failure, roll the row back so a failed
    // `add` never leaves an orphaned schedule with no matching timer.
    if let Err(e) = install_timer(&id, &spec, &cwd, &forge_exe, &policy) {
        let _ = store.remove_schedule(&id);
        return Err(e).context("installing the OS timer");
    }

    println!(
        "✓ scheduled ({}) in {cwd}\n  task: {task}\n  id: {}",
        spec.describe(),
        &id[..id.len().min(8)]
    );
    Ok(())
}

fn list_schedules_cmd() -> Result<()> {
    let store = open_store()?;
    let rows = store.list_schedules().context("listing schedules")?;
    if rows.is_empty() {
        println!("no schedules registered — `forge schedule add \"<task>\" --every 30m`");
        return Ok(());
    }
    println!(
        "{:<10} {:<7} {:<16} {:<9} {:<30} TASK",
        "ID", "ENABLED", "SCHEDULE", "LAST RUN", "CWD"
    );
    for s in &rows {
        let id: String = s.id.chars().take(8).collect();
        let spec = ScheduleSpec::from_stored(&s.cron)
            .map(|sp| sp.describe())
            .unwrap_or_else(|| s.cron.clone());
        let last_run = s
            .last_run
            .map(fmt_age)
            .unwrap_or_else(|| "never".to_string());
        println!(
            "{:<10} {:<7} {:<16} {:<9} {:<30} {}",
            id,
            if s.enabled { "yes" } else { "no" },
            spec,
            last_run,
            s.cwd,
            s.task
        );
    }
    Ok(())
}

fn history_cmd(id_prefix: Option<&str>, limit: i64) -> Result<()> {
    let store = open_store()?;
    tick::sweep_dead_runs(&store)?;
    let schedule_id = id_prefix
        .map(|prefix| resolve_schedule_id(&store, prefix))
        .transpose()?;
    let runs = store.list_schedule_runs(schedule_id.as_deref(), limit.clamp(1, 500))?;
    if runs.is_empty() {
        println!("no runs recorded yet");
        return Ok(());
    }
    println!(
        "{:<10} {:<11} {:<8} {:<9} {:<10} DETAIL",
        "SCHEDULE", "STATUS", "TRIGGER", "WHEN", "SESSION"
    );
    for run in &runs {
        let short = |id: &str| id.chars().take(8).collect::<String>();
        let detail = run
            .error
            .as_deref()
            .or(run.summary.as_deref())
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("");
        println!(
            "{:<10} {:<11} {:<8} {:<9} {:<10} {}",
            short(&run.schedule_id),
            run.status,
            run.trigger,
            fmt_age(run.started_at),
            run.session_id.as_deref().map(short).unwrap_or_default(),
            detail
        );
    }
    Ok(())
}

fn remove_schedule_cmd(id_prefix: &str) -> Result<()> {
    let store = open_store()?;
    let id = resolve_schedule_id(&store, id_prefix)?;
    uninstall_timer(&id)?;
    store.remove_schedule(&id).context("deleting schedule")?;
    println!("✓ removed schedule {}", &id[..id.len().min(8)]);
    Ok(())
}

fn resolve_schedule_id(store: &Store, prefix: &str) -> Result<String> {
    let mut matches = store
        .matching_schedule_ids(prefix)
        .context("looking up schedule")?;
    match matches.len() {
        0 => anyhow::bail!("no schedule matching '{prefix}' — see `forge schedule list`"),
        1 => Ok(matches.remove(0)),
        n => anyhow::bail!("'{prefix}' is ambiguous ({n} schedules match) — use more characters"),
    }
}

// ---------------------------------------------------------------------------
// POSIX cron → native calendar triggers.
//
// `--cron` used to mean "systemd OnCalendar=", so `cron:0 6 * * 1` — what everyone actually types,
// and what the desktop's cadence field advertises — was written straight into a unit that systemd

mod cron;
pub(crate) use cron::parse_posix_cron;

// ---------------------------------------------------------------------------
mod native;
pub(crate) use native::{install_timer, quote_unit_arg, uninstall_timer};
pub(crate) mod tick;
#[cfg(test)]
use native::{
    render_launchd_plist, render_schtasks_create_args, render_systemd_service, render_systemd_timer,
};

#[cfg(test)]
mod tests {
    use super::*;
    use forge_store::SchedulePolicy;

    #[test]
    fn parse_every_handles_units_and_rejects_garbage() {
        assert_eq!(
            parse_every("30m").unwrap(),
            std::time::Duration::from_secs(1800)
        );
        assert_eq!(
            parse_every("1h").unwrap(),
            std::time::Duration::from_secs(3600)
        );
        assert_eq!(
            parse_every("2d").unwrap(),
            std::time::Duration::from_secs(172_800)
        );
        assert_eq!(
            parse_every("60s").unwrap(),
            std::time::Duration::from_secs(60)
        );
        assert!(parse_every("59s").is_err());
        assert!(parse_every("1s").is_err());
        assert!(parse_every("abc").is_err());
        assert!(parse_every("0m").is_err());
        assert!(parse_every("10x").is_err());
        assert!(parse_every("30\u{e9}").is_err());
        assert!(parse_every("\u{1f600}\u{1f600}").is_err());
        assert!(parse_every("18446744073709551615d").is_err());
    }

    #[test]
    fn parse_at_handles_valid_and_invalid_times() {
        assert_eq!(parse_at("09:30").unwrap(), (9, 30));
        assert_eq!(parse_at("23:59").unwrap(), (23, 59));
        assert!(parse_at("24:00").is_err());
        assert!(parse_at("9").is_err());
        assert!(parse_at("09:60").is_err());
    }

    #[test]
    fn schedule_spec_stored_round_trips() {
        let every = ScheduleSpec::Every(std::time::Duration::from_secs(1800));
        assert_eq!(every.to_stored(), "every:1800");
        assert_eq!(ScheduleSpec::from_stored("every:1800"), Some(every));

        let daily = ScheduleSpec::Daily { hour: 9, minute: 5 };
        assert_eq!(daily.to_stored(), "daily:09:05");
        assert_eq!(ScheduleSpec::from_stored("daily:09:05"), Some(daily));

        let cron = ScheduleSpec::Cron("Mon *-*-* 09:00:00".to_string());
        assert_eq!(cron.to_stored(), "cron:Mon *-*-* 09:00:00");
        assert_eq!(
            ScheduleSpec::from_stored("cron:Mon *-*-* 09:00:00"),
            Some(cron)
        );

        assert_eq!(ScheduleSpec::from_stored("garbage"), None);
    }

    #[test]
    fn systemd_service_unit_contains_task_cwd_and_exec() {
        let unit = render_systemd_service("abc123", "/home/user/proj", "/usr/local/bin/forge");
        assert!(unit.contains("WorkingDirectory=/home/user/proj"));
        assert!(unit.contains("ExecStart=\"/usr/local/bin/forge\" schedule tick \"abc123\""));

        let spaced = render_systemd_service("abc123", "/tmp/project", "/home/me/Forge Bin/forge");
        assert!(spaced.contains("ExecStart=\"/home/me/Forge Bin/forge\" schedule tick \"abc123\""));
    }

    /// The `OnCalendar=` values a spec renders to, one per line.
    fn on_calendar_of(expr: &str) -> Vec<String> {
        render_systemd_timer(
            "abc123",
            &ScheduleSpec::Cron(expr.into()),
            &SchedulePolicy::default(),
        )
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("OnCalendar=").map(str::to_string))
        .collect()
    }

    #[test]
    fn posix_cron_translates_to_on_calendar() {
        assert_eq!(on_calendar_of("0 6 * * 1"), ["Mon *-*-* 06:00:00"]);
        assert_eq!(on_calendar_of("0 6 * * MON"), ["Mon *-*-* 06:00:00"]);
        assert_eq!(on_calendar_of("@daily"), ["*-*-* 00:00:00"]);
        assert_eq!(on_calendar_of("* * * * *"), ["*-*-* *:*:00"]);
        assert_eq!(on_calendar_of("*/15 * * * *"), ["*-*-* *:00,15,30,45:00"]);
        assert_eq!(on_calendar_of("0 0 1 * *"), ["*-*-01 00:00:00"]);
        assert_eq!(on_calendar_of("30 2 * JAN,JUL *"), ["*-01,07-* 02:30:00"]);
        assert_eq!(
            on_calendar_of("0 9 * * MON-FRI"),
            ["Mon,Tue,Wed,Thu,Fri *-*-* 09:00:00"]
        );
        // Sunday is 0 or 7; both fold onto the same day.
        assert_eq!(on_calendar_of("0 0 * * 7"), ["Sun *-*-* 00:00:00"]);
        // `*/2` sets Vixie's star flag, so day-of-month still ANDs with day-of-week, but the value
        // set is not `*` and must be enumerated.
        assert_eq!(
            on_calendar_of("0 0 */10 * MON"),
            ["Mon *-*-01,11,21,31 00:00:00"]
        );
    }

    #[test]
    fn cron_dom_dow_or_becomes_two_on_calendar_lines() {
        // POSIX ORs day-of-month with day-of-week when both are restricted; one OnCalendar line
        // would AND them and fire only on Mondays that fall on the 1st.
        assert_eq!(
            on_calendar_of("0 0 1 * MON"),
            ["*-*-01 00:00:00", "Mon *-*-* 00:00:00"]
        );
    }

    #[test]
    fn non_cron_expressions_pass_through_to_on_calendar_verbatim() {
        // Back-compat: `--cron` meant "systemd OnCalendar=" before the translator existed, and rows
        // written then must still render byte-identically.
        for expr in [
            "Mon *-*-* 09:00:00",
            "*-*-* 06:00:00",
            "Mon..Fri *-*-* 09,17:00:00",
            "hourly",
            "weekly",
        ] {
            assert_eq!(on_calendar_of(expr), [expr], "pass-through of `{expr}`");
        }
    }

    #[test]
    fn parse_posix_cron_rejects_what_it_does_not_understand() {
        for expr in [
            "",
            "0 6 * *",         // four fields
            "0 6 * * * *",     // six fields
            "60 0 * * *",      // minute out of range
            "0 24 * * *",      // hour out of range
            "0 0 0 * *",       // day-of-month is 1-based
            "0 0 * 13 *",      // month out of range
            "0 0 * * 8",       // day-of-week is 0-7
            "*/0 * * * *",     // zero step
            "0 0 * * FRI-MON", // reversed range, an error in Vixie cron
            "a b c d e",
            "@reboot",
            "Mon *-*-* 09:00:00",
        ] {
            assert!(
                parse_posix_cron(expr).is_none(),
                "`{expr}` should not parse as POSIX cron"
            );
        }
    }

    #[test]
    fn describe_names_the_dialect_that_was_recognised() {
        assert_eq!(
            ScheduleSpec::Cron("0 6 * * 1".into()).describe(),
            "cron `0 6 * * 1`"
        );
        assert_eq!(
            ScheduleSpec::Cron("Mon *-*-* 06:00:00".into()).describe(),
            "OnCalendar `Mon *-*-* 06:00:00`"
        );
    }

    /// Every expression we generate must actually be accepted by systemd. Skips when
    /// `systemd-analyze` is missing (macOS, Windows, minimal CI images).
    #[test]
    fn generated_on_calendar_expressions_are_valid_systemd() {
        let probe = std::process::Command::new("systemd-analyze")
            .args(["calendar", "*-*-* 00:00:00"])
            .output();
        let Ok(probe) = probe else {
            eprintln!("skipping: systemd-analyze not available");
            return;
        };
        if !probe.status.success() {
            eprintln!("skipping: systemd-analyze cannot parse a known-good expression");
            return;
        }

        for expr in [
            "0 6 * * 1",
            "* * * * *",
            "*/15 * * * *",
            "0 0 1 * *",
            "30 2 * JAN,JUL *",
            "0 9 * * MON-FRI",
            "0 0 1 * MON",
            "15,45 8-17 * * *",
            "@weekly",
        ] {
            for line in on_calendar_of(expr) {
                let out = std::process::Command::new("systemd-analyze")
                    .args(["calendar", &line])
                    .output()
                    .expect("running systemd-analyze");
                assert!(
                    out.status.success(),
                    "systemd rejected `{line}` (from cron `{expr}`): {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
        }
    }
    #[test]
    fn systemd_timer_unit_encodes_every_daily_and_cron() {
        let every = render_systemd_timer(
            "abc123",
            &ScheduleSpec::Every(std::time::Duration::from_secs(1800)),
            &SchedulePolicy::default(),
        )
        .unwrap();
        assert!(every.contains("OnUnitActiveSec=1800s"));

        let daily = render_systemd_timer(
            "abc123",
            &ScheduleSpec::Daily {
                hour: 9,
                minute: 30,
            },
            &SchedulePolicy::default(),
        )
        .unwrap();
        assert!(daily.contains("OnCalendar=*-*-* 09:30:00"));

        let cron = render_systemd_timer(
            "abc123",
            &ScheduleSpec::Cron("*-*-* 06:00:00".into()),
            &SchedulePolicy::default(),
        )
        .unwrap();
        assert!(cron.contains("OnCalendar=*-*-* 06:00:00"));
    }

    #[test]
    fn systemd_timer_appends_the_zone_and_maps_misfire_to_persistent() {
        let policy = SchedulePolicy {
            tz: Some("Asia/Tokyo".into()),
            misfire: "skip".into(),
            ..Default::default()
        };
        let weekdays =
            render_systemd_timer("abc123", &ScheduleSpec::Cron("0 3 * * 1-5".into()), &policy)
                .unwrap();
        assert!(weekdays.contains("OnCalendar=Mon,Tue,Wed,Thu,Fri *-*-* 03:00:00 Asia/Tokyo"));
        assert!(weekdays.contains("Persistent=false"));
        let daily = render_systemd_timer(
            "abc123",
            &ScheduleSpec::Daily { hour: 9, minute: 5 },
            &policy,
        )
        .unwrap();
        assert!(daily.contains("OnCalendar=*-*-* 09:05:00 Asia/Tokyo"));
        let local = render_systemd_timer(
            "abc123",
            &ScheduleSpec::Daily { hour: 9, minute: 5 },
            &SchedulePolicy::default(),
        )
        .unwrap();
        assert!(local.contains("OnCalendar=*-*-* 09:05:00\n"));
        assert!(local.contains("Persistent=true"));
    }

    #[test]
    fn launchd_and_schtasks_refuse_a_foreign_zone() {
        let policy = SchedulePolicy {
            tz: Some("Asia/Tokyo".into()),
            ..Default::default()
        };
        let spec = ScheduleSpec::Daily { hour: 3, minute: 0 };
        let mac = render_launchd_plist("abc123", "/Users/me", "/bin/forge", &spec, &policy)
            .unwrap_err()
            .to_string();
        assert!(mac.contains("Asia/Tokyo") && mac.contains("macOS"), "{mac}");
        let win = render_schtasks_create_args("abc123", "C:\\x", "forge.exe", &spec, &policy)
            .unwrap_err()
            .to_string();
        assert!(win.contains("Windows"), "{win}");
    }

    #[test]
    fn launchd_plist_contains_task_cwd_and_interval() {
        let plist = render_launchd_plist(
            "abc123",
            "/Users/me/proj",
            "/usr/local/bin/forge",
            &ScheduleSpec::Every(std::time::Duration::from_secs(3600)),
            &SchedulePolicy::default(),
        )
        .unwrap();
        assert!(plist.contains("<string>tick</string>"));
        assert!(plist.contains("<string>abc123</string>"));
        assert!(plist.contains("<string>/Users/me/proj</string>"));
        assert!(plist.contains("<key>StartInterval</key>\n    <integer>3600</integer>"));
        assert!(plist.contains("dev.forge.schedule.abc123"));
    }

    fn launchd_plist_of(expr: &str) -> Result<String> {
        render_launchd_plist(
            "abc123",
            "/Users/me",
            "/usr/local/bin/forge",
            &ScheduleSpec::Cron(expr.into()),
            &SchedulePolicy::default(),
        )
    }

    #[test]
    fn launchd_plist_translates_cron_to_calendar_intervals() {
        let plist = launchd_plist_of("0 6 * * 1").unwrap();
        assert!(plist.contains("<key>StartCalendarInterval</key>"));
        assert!(plist.contains("<key>Weekday</key>\n            <integer>1</integer>"));
        assert!(plist.contains("<key>Hour</key>\n            <integer>6</integer>"));
        assert!(plist.contains("<key>Minute</key>\n            <integer>0</integer>"));
        // Wildcard fields are expressed by leaving the key out entirely.
        assert!(!plist.contains("<key>Day</key>"));
        assert!(!plist.contains("<key>Month</key>"));

        // launchd entries have no repetition syntax, so two minutes × two hours is four dicts.
        let spread = launchd_plist_of("0,30 9,17 * * *").unwrap();
        assert_eq!(spread.matches("        <dict>").count(), 4);
    }

    #[test]
    fn launchd_or_case_splits_into_day_and_weekday_entries() {
        // `1st OR any Monday`: launchd fires when ANY entry matches, so the OR is expressible as
        // one Day-keyed entry plus one Weekday-keyed entry — never both keys in one dict.
        let plist = launchd_plist_of("0 0 1 * MON").unwrap();
        assert_eq!(plist.matches("        <dict>").count(), 2);
        assert!(plist.contains("<key>Day</key>\n            <integer>1</integer>"));
        assert!(plist.contains("<key>Weekday</key>\n            <integer>1</integer>"));
    }

    #[test]
    fn launchd_rejects_and_of_two_restricted_day_fields() {
        // `*/10` sets the star flag, so POSIX ANDs it with the weekday — a combination launchd has
        // no defined behaviour for.
        let err = launchd_plist_of("0 0 */10 * MON").unwrap_err().to_string();
        assert!(err.contains("Day and Weekday"), "{err}");
        assert!(err.contains("`*`"), "{err}");
    }

    #[test]
    fn launchd_still_rejects_on_calendar_expressions() {
        let err = launchd_plist_of("Mon *-*-* 09:00:00")
            .unwrap_err()
            .to_string();
        assert!(err.contains("OnCalendar"), "{err}");
        assert!(err.contains("0 6 * * 1"), "{err}");
    }

    #[test]
    fn schtasks_args_contain_task_cwd_and_interval() {
        let args = render_schtasks_create_args(
            "abc123",
            "C:\\Users\\me\\proj",
            "C:\\forge\\forge.exe",
            &ScheduleSpec::Every(std::time::Duration::from_secs(1800)),
            &SchedulePolicy::default(),
        )
        .unwrap();
        let joined = args.join(" ");
        assert!(joined.contains("schedule tick abc123"));
        assert!(joined.contains("C:\\Users\\me\\proj"));
        assert!(joined.contains("/SC MINUTE"));
        assert!(joined.contains("/MO 30"));
        assert!(joined.contains("forge-abc123"));

        let spaced = render_schtasks_create_args(
            "abc123",
            "C:\\Users\\Jane Doe\\proj",
            "C:\\Forge Bin\\forge.exe",
            &ScheduleSpec::Every(std::time::Duration::from_secs(1800)),
            &SchedulePolicy::default(),
        )
        .unwrap()
        .join(" ");
        assert!(spaced.contains("cd /d \"\"C:\\Users\\Jane Doe\\proj\"\""));

        let error = render_schtasks_create_args(
            "abc123",
            "C:\\x",
            "forge.exe",
            &ScheduleSpec::Every(std::time::Duration::from_secs(45)),
            &SchedulePolicy::default(),
        )
        .expect_err("Windows cannot represent sub-minute schedules");
        assert!(error.to_string().contains("whole minutes"));

        let daily_error = render_schtasks_create_args(
            "abc123",
            "C:\\x",
            "forge.exe",
            &ScheduleSpec::Every(std::time::Duration::from_secs(86_400)),
            &SchedulePolicy::default(),
        )
        .expect_err("Windows cannot represent daily minute intervals");
        assert!(daily_error.to_string().contains("1439"));
    }

    fn schtasks_trigger_of(expr: &str) -> Result<String> {
        let args = render_schtasks_create_args(
            "abc123",
            "C:\\x",
            "forge.exe",
            &ScheduleSpec::Cron(expr.into()),
            &SchedulePolicy::default(),
        )?;
        // Everything from `/SC` on is the trigger; the prefix is the task name and command line.
        let start = args.iter().position(|a| a == "/SC").expect("a /SC trigger");
        Ok(args[start..].join(" "))
    }

    #[test]
    fn schtasks_translates_the_cron_shapes_windows_can_express() {
        assert_eq!(
            schtasks_trigger_of("* * * * *").unwrap(),
            "/SC MINUTE /MO 1"
        );
        assert_eq!(
            schtasks_trigger_of("*/15 * * * *").unwrap(),
            "/SC MINUTE /MO 15"
        );
        assert_eq!(
            schtasks_trigger_of("30 * * * *").unwrap(),
            "/SC HOURLY /MO 1 /ST 00:30"
        );
        assert_eq!(
            schtasks_trigger_of("0 */6 * * *").unwrap(),
            "/SC HOURLY /MO 6 /ST 00:00"
        );
        assert_eq!(
            schtasks_trigger_of("0 2 * * *").unwrap(),
            "/SC DAILY /ST 02:00"
        );
        assert_eq!(
            schtasks_trigger_of("0 6 * * MON,WED").unwrap(),
            "/SC WEEKLY /D MON,WED /ST 06:00"
        );
        assert_eq!(
            schtasks_trigger_of("0 0 1,15 * *").unwrap(),
            "/SC MONTHLY /D 1,15 /ST 00:00"
        );
        assert_eq!(
            schtasks_trigger_of("0 0 1 JAN,JUL *").unwrap(),
            "/SC MONTHLY /D 1 /M JAN,JUL /ST 00:00"
        );
    }

    #[test]
    fn schtasks_rejects_what_it_cannot_express_with_a_reason() {
        // The DOM/DOW OR: a Windows task has exactly one trigger schedule.
        let or = schtasks_trigger_of("0 0 1 * MON").unwrap_err().to_string();
        assert!(or.contains("day-of-month OR day-of-week"), "{or}");
        assert!(or.contains("two schedules"), "{or}");

        // Several start times a day.
        let many = schtasks_trigger_of("0 9,17 * * *").unwrap_err().to_string();
        assert!(many.contains("2 start times a day"), "{many}");

        // Every day of specific months.
        let months = schtasks_trigger_of("0 0 * JAN *").unwrap_err().to_string();
        assert!(
            months.contains("MONTHLY trigger needs specific days"),
            "{months}"
        );

        // OnCalendar strings remain unsupported on Windows, as before.
        let calendar = schtasks_trigger_of("Mon *-*-* 09:00:00")
            .unwrap_err()
            .to_string();
        assert!(calendar.contains("OnCalendar"), "{calendar}");
    }
}
