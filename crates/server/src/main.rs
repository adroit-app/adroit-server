mod driver;
mod keeper;
mod log;

fn main() {
    log::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Ahead of settling the instance: the keeper is told its socket, and
    // outlives every server that asks it.
    if args.first().is_some_and(|arg| arg == "keeper") {
        std::process::exit(keeper::run(&args[1..]));
    }
    if args.first().is_some_and(|arg| arg == "approvals") {
        std::process::exit(approvals(&args[1..]));
    }
    if args.first().is_some_and(|arg| arg == "driver") {
        std::process::exit(driver::run(&args[1..]));
    }
    if args.first().is_some_and(|arg| arg == "__startup_lease") {
        std::process::exit(adroit_host::startup_lease(&args[1..]));
    }
    // Ahead of settling the instance: the program it keeps is handed the
    // environment exactly as its terminal was.
    if args.first().is_some_and(|arg| arg == adroit_host::KEEP) {
        std::process::exit(adroit_host::keep(&args[1..]));
    }
    #[cfg(windows)]
    if args.first().is_some_and(|arg| arg == adroit_host::HOLD) {
        std::process::exit(adroit_host::hold(&args[1..]));
    }
    use adroit_host::cli::{Command, RemoteCommand, USAGE, command, set_aside, settle_instance};
    // Run from inside an agent's account, such as by its MCP server or a
    // command its session runs, the server finds its instance where it is
    // outside the account, not where the account moved the agent's folders.
    for (name, value) in adroit_agents::own_login::outside(std::env::vars_os()) {
        // SAFETY: no other thread exists yet.
        unsafe {
            match value {
                Some(value) => std::env::set_var(&name, value),
                None => std::env::remove_var(&name),
            }
        }
    }
    let (environment, args) = match adroit_host::cli::environment_named(&args) {
        Ok((environment, rest)) => (environment, rest.to_vec()),
        Err(text) => {
            eprintln!("adroit-server: {text}");
            std::process::exit(2);
        }
    };
    if environment.is_some() {
        eprintln!("adroit-server: name an environment to the adroit command instead");
        std::process::exit(2);
    }
    let asked = command(&args);
    // Ahead of settling the instance: the agent's program is handed the
    // environment exactly as its login leaves it.
    if let Some(Command::InOwnLogin(rest)) = &asked {
        std::process::exit(adroit_agents::own_login::run(rest));
    }
    for name in set_aside(|name| std::env::var(name).ok()) {
        // SAFETY: no other thread exists yet.
        unsafe { std::env::remove_var(name) };
    }
    let given = match &asked {
        Some(Command::Window { instance, .. } | Command::Remote { instance, .. }) => {
            instance.clone()
        }
        Some(Command::Host(_) | Command::Daemon(_)) => std::env::var("ADROIT_WORK_INSTANCE").ok(),
        _ => None,
    };
    // Every process started from here belongs to the instance it settles on.
    if let Err(e) = settle_instance(given) {
        eprintln!("adroit-server: {e}");
        std::process::exit(2);
    }
    if matches!(
        asked,
        Some(
            Command::Daemon(_)
                | Command::Host(_)
                | Command::Remote {
                    operation: RemoteCommand::Host | RemoteCommand::Daemon,
                    ..
                }
        )
    ) {
        // SAFETY: the host runtime has not started any threads.
        unsafe {
            std::env::remove_var("ADROIT_ENVIRONMENT");
        }
        let names = std::env::vars_os().map(|(key, _)| key.to_string_lossy().into_owned());
        for key in adroit_host::env::inherited(names) {
            // SAFETY: the host runtime has not created any threads yet.
            unsafe { std::env::remove_var(key) };
        }
    }
    let code = match asked {
        None => {
            eprintln!("{USAGE}");
            2
        }
        Some(Command::Version) => {
            println!("adroit-server {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some(Command::Session(rest)) => adroit_host::session_cli(&rest),
        Some(Command::Terminal(rest)) => adroit_host::terminal_cli(&rest),
        Some(Command::Mcp(rest)) => adroit_host::delegation::bridge::cli(&rest),
        Some(Command::Daemon(asked)) => adroit_host::daemon_cli(asked),
        Some(Command::Host(asked)) => adroit_host::host_cli(asked),
        Some(Command::Remote { operation, .. }) => adroit_host::remote::cli(operation),
        Some(Command::Connect | Command::Discover | Command::Pair { .. }) => {
            eprintln!("adroit-server: reaching a work machine is the adroit command's");
            2
        }
        Some(Command::Editor(_) | Command::Window { .. }) => {
            eprintln!("adroit-server: the window is Adroit Desktop's");
            2
        }
        Some(Command::InOwnLogin(_)) => unreachable!("run before the instance is settled"),
    };
    std::process::exit(code)
}

/// `adroit-server approvals <socket>`: the permission prompt tool a Claude Code
/// session's driver gives it, as an MCP server on stdio.
fn approvals(args: &[String]) -> i32 {
    let [socket] = args else {
        eprintln!("usage: adroit-server approvals <socket>");
        return 2;
    };
    let served = tokio::runtime::Runtime::new().and_then(|runtime| {
        runtime.block_on(adroit_drivers::approvals::serve(
            std::path::Path::new(socket),
            tokio::io::stdin(),
            tokio::io::stdout(),
        ))
    });
    match served {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("adroit-server: {error}");
            1
        }
    }
}
