//! ipmicfg — an intuitive IPMI/BMC command-line tool.
//!
//! Built on top of the pure-Rust [`ipmi-rs`](https://github.com/datdenkikniet/ipmi-rs)
//! library. Provides three pillars of day-to-day BMC work:
//!
//! * **Initial configuration** — `lan`, `boot`, `user`, `power`, `identify`, `bmc`
//! * **Monitoring** — `status`, `sensors`, `cooling`, `dell`, `fujitsu`, `power monitor`, `sel`
//! * **Inventory** — `inventory` (FRU + device discovery)

mod cli;
mod cmd;
mod conn;
mod fru;
mod sdr;
mod ui;

use cli::{Cli, Command};
use conn::Conn;

fn main() -> std::process::ExitCode {
    restore_default_sigpipe();
    let cli = Cli::parse_args();
    ui::init_color(cli.no_color);

    match run(&cli) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {}", ui::red("error:"), e);
            std::process::ExitCode::FAILURE
        }
    }
}

/// Rust masks `SIGPIPE` at startup, which turns a closed stdout (`ipmicfg sensors | head`)
/// into a panic on the next print. Restore the default disposition so the process exits
/// quietly the way every other command-line tool does.
fn restore_default_sigpipe() {
    // SAFETY: `signal` with `SIG_DFL` is async-signal-safe and runs before any threads
    // are spawned; it only resets a disposition Rust's runtime set for us.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

fn run(cli: &Cli) -> Result<(), String> {
    if let Some(reference) = cli.command.bios_reference() {
        println!("{reference}");
        return Ok(());
    }
    if let Command::Fujitsu(args) = &cli.command {
        if let Some(result) = cmd::fujitsu::run_profile(args, &cli.conn, cli.timeout()) {
            return result;
        }
    }
    let target = cli.conn.target()?;
    if let Command::Dell(args) = &cli.command {
        if !target.is_primary_local() {
            return Err("Dell settings require the primary local IPMI device. \
                 Omit --host and any secondary --device when using this command."
                .into());
        }
        if let Some(path) = args.saved_report() {
            return cmd::dell::import(args, path);
        }
    }
    let mut conn = Conn::connect(&target, cli.timeout(), cli.command.session_privilege())
        .map_err(|e| format!("failed to connect: {e}"))?;

    match &cli.command {
        Command::Status => cmd::status::run(&mut conn),
        Command::Sensors(args) => cmd::sensors::run(&mut conn, args),
        Command::Cooling(args) => cmd::cooling::run(&mut conn, &target, args),
        Command::Dell(args) => cmd::dell::run(&mut conn, cli.conn.device_path(), args),
        Command::Fujitsu(args) => cmd::fujitsu::run(&mut conn, &target, args),
        Command::Sel(args) => cmd::sel::run(&mut conn, args),
        Command::Inventory(args) => cmd::inventory::run(&mut conn, args),
        Command::Lan(args) => cmd::lan::run(&mut conn, args),
        Command::Boot(args) => cmd::boot::run(&mut conn, args),
        Command::User(args) => cmd::user::run(&mut conn, args),
        Command::Power(args) => cmd::power::run(&mut conn, args),
        Command::Identify(args) => cmd::identify::run(&mut conn, args),
        Command::Bmc(args) => cmd::bmc::run(&mut conn, args),
        Command::Raw(args) => cmd::raw::run(&mut conn, args),
    }
}
