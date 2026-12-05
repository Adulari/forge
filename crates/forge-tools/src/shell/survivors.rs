//! What a foreground group kill actually killed, and the note that says so.

/// Processes still alive in `pgid` that are not the (already exited) shell itself.
///
/// This is what makes the foreground group kill honest. Without it, `cmd &` in a normal call looks
/// like it worked — the call returns 0, the model moves on — and the process is SIGKILLed a
/// millisecond later with nothing said. Naming the casualties turns a silent, repeatable mystery
/// into one line the model can act on.
#[cfg(target_os = "linux")]
pub fn survivors_in_group(pgid: i32) -> Vec<(i32, String)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if pid == pgid {
            continue; // the shell we just waited on
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // `comm` is parenthesised and may contain spaces, so the fixed fields start after the
        // last ')': state, ppid, pgrp.
        let Some((name, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let (Some(state), Some(pgrp)) = (fields.first(), fields.get(2)) else {
            continue;
        };
        if *state == "Z" {
            continue; // already dead, just not reaped
        }
        if pgrp.parse::<i32>() == Ok(pgid) {
            let comm = name.rsplit_once('(').map(|(_, c)| c).unwrap_or("?");
            found.push((pid, comm.to_string()));
        }
    }
    found.sort();
    found
}

#[cfg(not(target_os = "linux"))]
pub fn survivors_in_group(_pgid: i32) -> Vec<(i32, String)> {
    Vec::new()
}

/// The note appended to a foreground result when the group kill actually killed something.
pub fn survivor_note(survivors: &[(i32, String)]) -> String {
    let listed: Vec<String> = survivors
        .iter()
        .take(4)
        .map(|(pid, comm)| format!("{comm}({pid})"))
        .collect();
    let more = survivors.len().saturating_sub(listed.len());
    let more = if more > 0 {
        format!(" +{more} more")
    } else {
        String::new()
    };
    format!(
        "  (killed {} process(es) this command left running: {}{more} — a foreground call does \
         not keep processes alive past its return, and `nohup`/`&` do not change that because the \
         child keeps this call's process group. To start something that must keep running, set \
         background:true)",
        survivors.len(),
        listed.join(", ")
    )
}
