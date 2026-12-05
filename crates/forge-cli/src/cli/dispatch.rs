use anyhow::{Context, Result};

use crate::cli::args::claude_compat::InputFormat;
use crate::cli::commands::run::RunRequest;

use crate::*;

pub(crate) async fn dispatch(command: Command) -> Result<()> {
    match command {
        Command::Run {
            prompt,
            mock,
            mode,
            tui,
            // `run` is plain by default; `--plain` is accepted for symmetry with `chat` and is a
            // no-op here (clap already rejects `--plain --tui` together).
            plain: _,
            r#continue,
            all_dirs,
            resume,
            model,
            output_format,
            publish_to_fleet,
            no_publish_to_fleet,
            wait_for_outage,
            usage_json,
            claude,
            session,
        } => {
            let mode = session.effective_mode(mode);
            if claude.include_partial_messages && output_format != OutputFormat::StreamJson {
                anyhow::bail!("--include-partial-messages needs --output-format stream-json");
            }
            if tui && claude.input_format == Some(InputFormat::StreamJson) {
                anyhow::bail!("--input-format stream-json reads stdin, so it cannot run in --tui");
            }
            if let Some(models) = &session.fallback_model {
                crate::cli::commands::run::ensure_pin_providers_known(models)?;
            }
            crate::cli::commands::run::claude_flags::install(&claude, &session)?;
            // Unified continuity with `chat`: --continue / --resume <id> / bare --resume (picker).
            // The picker needs the interactive TUI, so treat the headless run as "plain".
            let store = open_store()?;
            let resume_id = match resolve_resume_mode(r#continue, all_dirs, resume, &store, !tui)? {
                ResumeMode::Id(id) => Some(id),
                ResumeMode::Fresh => None,
                ResumeMode::Picker => anyhow::bail!(
                    "the interactive resume picker isn't available for `forge run` — pass \
                     `--resume <id>` / `--continue`, or use `forge chat --resume`"
                ),
            };
            // `--session-id` creates the row now and the run resumes it, so the id holds from
            // the first event on.
            let resume_id = match &session.session_id {
                Some(id) => Some(
                    crate::cli::commands::run::print_run::create_session_with_id(
                        &store,
                        id,
                        mode.map(Into::into),
                    )?,
                ),
                None => resume_id,
            };
            let mut system = session.system.clone();
            for path in &session.append_system_prompt_file {
                system.push(std::fs::read_to_string(path).with_context(|| {
                    format!("reading --append-system-prompt-file {}", path.display())
                })?);
            }
            let dirs = crate::cli::commands::run::claude_flags::added_dirs(&session.add_dir)?;
            if !dirs.is_empty() {
                system.push(format!(
                    "Additional working directories you may read and edit: {}",
                    dirs.join(", ")
                ));
            }
            run(RunRequest {
                prompt: prompt.join(" "),
                mock,
                mode,
                tui,
                resume: resume_id,
                pin: model,
                system,
                output_format,
                publish_to_fleet,
                local_only: no_publish_to_fleet
                    || claude.needs_local_session()
                    || session.needs_local_session(),
                usage_json,
                wait_for_outage,
                print: claude.print,
                verbose: claude.verbose,
                quiet: claude.quiet,
                partial_messages: claude.include_partial_messages,
                stream_input: claude.input_format == Some(InputFormat::StreamJson),
                never_ask: session.permission_mode
                    == Some(crate::cli::args::session_flags::ClaudePermissionMode::DontAsk),
                setup: crate::cli::commands::run::print_run::RunSetup::from_flags(
                    &claude, &session,
                ),
            })
            .await
        }
        Command::Serve {
            local,
            lan: _,
            tunnel,
            anywhere,
            tailscale,
            port,
            rotate_token,
            mock,
            cmd,
        } => {
            if let Some(cmd) = cmd {
                return crate::serve_clients_cli::run(cmd);
            }
            if anywhere {
                eprintln!(
                    "warning: `forge serve --anywhere` is deprecated; use `forge serve --tunnel`"
                );
            }
            crate::serve::serve_cmd(
                local,
                tunnel || anywhere,
                port,
                rotate_token,
                mock,
                tailscale,
            )
            .await
        }
        Command::Host { cmd } => crate::cli::commands::host::host_cmd(cmd),
        Command::Anywhere { cmd } => crate::anywhere::anywhere_cmd(cmd).await,
        Command::Attach {
            id,
            url,
            token,
            list,
        } => crate::attach::attach_cmd(id, url, token, list).await,
        Command::Board {
            url,
            token,
            project,
            all,
        } => crate::board::board_cmd(url, token, project, all).await,
        Command::Ide { cwd, url, token } => crate::ide_host::ide_cmd(cwd, url, token).await,
        Command::Dispatch { cmd, url, token } => {
            crate::cli::commands::dispatch::dispatch_cmd(cmd, url, token).await
        }
        Command::Brief {
            since,
            json,
            url,
            token,
        } => crate::cli::commands::brief::brief_cmd(since, json, url, token).await,
        Command::Send {
            target,
            message,
            steer,
            // `--follow-up` is the default; accepted only for symmetry with `--steer`.
            follow_up: _,
            url,
            token,
        } => crate::cli::commands::send::send_cmd(target, message, steer, url, token).await,
        Command::Ship {
            session,
            title,
            message,
            base,
            draft,
            method,
            url,
            token,
        } => {
            crate::cli::commands::ship::ship_cmd(
                session, title, message, base, draft, method, url, token,
            )
            .await
        }
        Command::Issues {
            start,
            no_worktree,
            watch,
            method,
            state,
            drain,
            parallel,
            budget,
            drain_status,
            cancel_drain,
            url,
            token,
        } => {
            crate::cli::commands::issues::issues_cmd(crate::cli::commands::issues::IssuesOpts {
                start,
                no_worktree,
                watch,
                method,
                state,
                drain,
                parallel: parallel.map(usize::from),
                budget,
                drain_status,
                cancel_drain,
                url,
                token,
            })
            .await
        }
        Command::Api {
            host,
            port,
            api_key,
            mock,
        } => crate::api_serve::api_serve_cmd(host, port, api_key, mock).await,
        Command::Chat {
            mut prompt,
            prompt_flag,
            mock,
            mode,
            r#continue,
            all_dirs,
            resume,
            plain,
            // `chat` defaults to the TUI; `--tui` is accepted for symmetry with `run` and is a
            // no-op here (clap already rejects `--plain --tui` together).
            tui: _,
            inline,
            fullscreen,
            model,
        } => {
            crate::startup_trace::mark("dispatch chat");
            prompt.extend(prompt_flag);
            crate::cli::commands::replay::share_store_handles();
            if !mock {
                forge_config::warm_provider_secrets();
            }
            // A resumed session counts its transcript's tokens for the gauge while it is built,
            // and a prompt given on the command line is sent at once: both need the vocabulary
            // before anyone has typed a key, so its build starts here, beside the terminal setup.
            if r#continue || resume.is_some() || !prompt.is_empty() {
                forge_core::tokens::warm_now();
            }
            let store = open_store()?;
            crate::startup_trace::mark("store opened for resume mode");
            let resume_mode = resolve_resume_mode(r#continue, all_dirs, resume, &store, plain)?;
            crate::startup_trace::mark("resume mode resolved");
            // Full-screen unless `--inline`; `--fullscreen` / `--inline` override the config default.
            let fullscreen = if inline {
                false
            } else if fullscreen {
                true
            } else {
                forge_config::load()
                    .map(|c| c.tui.fullscreen)
                    .unwrap_or(true)
            };
            let first = Some(prompt.join(" ")).filter(|p| !p.trim().is_empty());
            chat(mock, mode, resume_mode, plain, fullscreen, model, first).await
        }
        Command::Sessions {
            archived,
            all,
            unarchive,
            delete,
            yes,
            compact_db,
        } => match delete {
            Some(id) => sessions_delete_cmd(&id, yes, compact_db).await,
            None => sessions(archived, all, unarchive.as_deref()),
        },
        Command::Replay {
            ids,
            json,
            html,
            rerun,
            no_redact,
            search,
        } => {
            if let Some(query) = search {
                replay_search_cmd(&ids, &query, json, !no_redact)
            } else if rerun {
                replay_rerun_cmd(&ids).await
            } else {
                replay_cmd(&ids, json, html.as_deref(), !no_redact)
            }
        }
        Command::Fork {
            session,
            turn,
            model,
            rerun,
            mock,
        } => fork_cmd(&session, turn, model, rerun, mock).await,
        Command::Tree => tree_cmd(),
        Command::Blame { file, line, json } => blame_cmd(&file, line, json),
        Command::Assay { sub } => assay_cmd(sub).await,
        Command::Bench { sub } => match sub {
            BenchCmd::Swe {
                dataset,
                out,
                limit,
                model,
                workdir,
                agent,
                timeout_secs,
                attempts,
                judge,
            } => {
                bench::run_swe(
                    dataset,
                    out,
                    limit,
                    model,
                    workdir,
                    agent,
                    timeout_secs,
                    attempts,
                    judge,
                )
                .await
            }
            BenchCmd::Integrity {
                predictions,
                dataset,
                judge,
            } => bench::integrity_cmd(&predictions, &dataset, judge.as_deref()).await,
            BenchCmd::Tasks {
                suite,
                out,
                limit,
                tasks,
                skip,
                workdir,
                model,
                agent,
                clean,
                mock,
                attempts,
                timeout_secs,
            } => {
                bench::run_tasks(bench::TasksOptions {
                    suite,
                    out,
                    limit,
                    tasks,
                    skip,
                    workdir,
                    model,
                    agent,
                    clean,
                    mock,
                    attempts,
                    timeout_secs,
                })
                .await
            }
            BenchCmd::Recall {
                scenario,
                model,
                compact_cap,
                mock,
                turns_scale,
                skip_resume,
                keep_workdir,
                json,
                price_in,
                price_out,
            } => {
                bench::run_recall(bench::RecallOptions {
                    scenario,
                    model,
                    compact_cap,
                    mock,
                    turns_scale,
                    skip_resume,
                    keep_workdir,
                    json,
                    price_in_per_mtok: price_in,
                    price_out_per_mtok: price_out,
                })
                .await
            }
            BenchCmd::Export {
                metrics,
                out,
                integrity,
            } => bench::export_cmd(&metrics, &out, integrity.as_deref()),
            BenchCmd::Passk { reports } => bench::passk(&reports),
            BenchCmd::Report {
                runs,
                metrics,
                evals,
                shared_eval,
                record,
            } => bench::report(&bench::ReportInputs {
                runs,
                metrics,
                evals,
                shared_eval,
                record,
            }),
        },
        Command::Commands => commands_cmd(),
        Command::Models {
            probe,
            all,
            clear,
            disable,
            enable,
            disabled,
            report,
            repo,
            days,
            json,
        } => {
            if report {
                crate::cli::commands::models::model_report_cmd(repo, days, json)
            } else {
                models(probe, all, clear, disable, enable, disabled).await
            }
        }
        Command::Mesh {
            prompt,
            json,
            smoke,
        } => mesh_explain(prompt.join(" "), json, smoke).await,
        Command::Benchmarks {
            refresh,
            export_mirror,
            previous,
            allow_shrink,
        } => benchmarks_cmd(refresh, export_mirror, previous, allow_shrink).await,
        Command::Local { sub } => local_cmd(sub).await,
        Command::Doctor { fix } => {
            let fails = doctor::run(fix).await?;
            if fails > 0 {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Report(args) => {
            if let Some(kind) = args.selftest.clone() {
                let text = args
                    .message
                    .clone()
                    .unwrap_or_else(|| "selftest".to_string());
                crate::reporting::selftest(&kind, &text)
            } else {
                tokio::task::spawn_blocking(move || crate::reporting::run(args))
                    .await
                    .context("report task")?
            }
        }
        Command::Update { check, rollback } => {
            tokio::task::spawn_blocking(move || update::run_with(check, rollback))
                .await
                .context("update task")?
        }
        Command::Backup(args) => crate::cli::commands::backup::backup_cmd(args),
        Command::Auth {
            provider,
            remove,
            key,
            disable,
            enable,
            list,
            replace,
            account,
            switch,
            device,
            paste,
        } => {
            if provider == "xai-oauth" || provider == "xai_oauth" {
                auth_xai_oauth(remove, list, replace, account, switch).await
            } else if provider == "codex-oauth" || provider == "codex_oauth" {
                auth_codex_oauth(remove, list, replace, account, switch, device, paste).await
            } else if account.is_some() || switch {
                anyhow::bail!(
                    "--account/--switch are only meaningful for `forge auth xai-oauth` or \
                     `forge auth codex-oauth` (multi-account OAuth) — '{provider}' is a plain API-key provider"
                )
            } else {
                auth(
                    &provider,
                    remove,
                    key.as_deref(),
                    list,
                    replace,
                    crate::cli::commands::local::toggle_provider(disable, enable),
                )
            }
        }
        Command::Provider { cmd } => provider_cmd(cmd),
        Command::Setup => crate::onboarding::setup("forge setup"),
        Command::Init => crate::onboarding::setup("forge init"),
        Command::Mcp { cmd } => mcp_cmd(cmd).await,
        Command::Memory { cmd, global } => memory_cmd(cmd, global),
        Command::McpServe { transport, bind } => {
            let http = matches!(transport, crate::cli::args::ServeTransportArg::Http);
            mcp_serve::run(http, bind).await
        }
        Command::Browser(op) => crate::cli::commands::browser::browser_cmd(op).await,
        Command::Prs { op } => crate::cli::commands::prs::prs_cmd(op).await,
        Command::Worktree { op } => crate::cli::commands::worktree::worktree_cmd(op),
        Command::Lattice { op } => lattice_cmd(op).await,
        Command::Import { source } => import_cmd(source),
        Command::Switch(args) => crate::cli::commands::switch::switch_cmd(args).await,
        Command::Git { cmd } => git_cmd(cmd),
        Command::Nl { query, mode } => nl_cmd(query.join(" "), mode).await,
        Command::Skill { sub } => skill_cmd(sub).await,
        Command::Migrate { cmd } => migrate_cmd(cmd).await,
        Command::Plugin { cmd } => plugin_cmd(cmd).await,
        Command::SelfMcp { action } => self_mcp_cmd(action),
        Command::Schedule { cmd } => schedule_cmd(cmd),
        Command::Ci(a) => crate::cli::commands::ci::ci_cmd(a.cmd),
        Command::Notes { cmd } => crate::cli::commands::notes::notes_cmd(cmd),
        Command::Service { cmd } => service_cmd(cmd),
        Command::Queue { cmd } => queue_cmd(cmd),
        Command::Goal { cmd } => match cmd {
            GoalCmd::Show { session, json } => {
                crate::cli::commands::run::goal_show::goal_show_cmd(session.as_deref(), json)
            }
        },
        Command::Scoreboard => scoreboard_cmd(),
        Command::Stats { cmd } => stats_cmd(cmd),
        Command::Turns {
            since,
            session,
            limit,
            json,
            backfill,
            write,
        } => turns_cmd(crate::cli::commands::turns::TurnsArgs {
            since,
            session,
            limit,
            json,
            backfill,
            write,
        }),
        Command::Tour { demo } => tour_cmd(demo),
        Command::Trust { path, revoke, list } => {
            crate::cli::commands::trust::trust_cmd(path, revoke, list)
        }
        Command::Voice { op } => voice_cmd(op).await,
    }
}

/// Whether this run publishes itself to the fleet: an explicit flag wins over
/// `[remote] publish_local_runs`, and the config value applies when neither flag is given.
pub(crate) fn resolve_publish_to_fleet(publish: bool, no_publish: bool, configured: bool) -> bool {
    if publish {
        return true;
    }
    if no_publish {
        return false;
    }
    configured
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_publish_to_fleet_prefers_explicit_flags_over_config() {
        assert!(resolve_publish_to_fleet(true, false, false));
        assert!(!resolve_publish_to_fleet(false, true, true));
        assert!(resolve_publish_to_fleet(false, false, true));
        assert!(!resolve_publish_to_fleet(false, false, false));
    }
}
