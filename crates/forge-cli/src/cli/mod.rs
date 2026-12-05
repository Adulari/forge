pub(crate) mod args;
pub(crate) mod commands;
pub(crate) mod dispatch;

#[cfg(test)]
mod stack_tests;

/// Run `work` on a thread with [`crate::MAIN_STACK_BYTES`] of stack: the derived clap tree needs
/// more than the 2 MiB a test thread gets in a debug build, which is what `main` already accounts for.
#[cfg(test)]
pub(crate) fn on_main_stack<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(crate::MAIN_STACK_BYTES)
            .spawn_scoped(scope, work)
            .expect("spawn the main-stack thread")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

#[cfg(test)]
pub(crate) fn try_parse_cli<I, T>(args: I) -> Result<args::Cli, clap::Error>
where
    I: IntoIterator<Item = T> + Send,
    T: Into<std::ffi::OsString> + Clone + Send,
{
    use clap::Parser as _;
    on_main_stack(move || args::Cli::try_parse_from(args))
}
