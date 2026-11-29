//! `adroit-server driver <codex|pi|claude|opencode> --dir <dir> [--model <model>] [--program <agent>] [--first <n>] [--resume <conversation>]`:
//! one session's driver, as the keeper runs it.

pub fn run(args: &[String]) -> i32 {
    let Some((agent, rest)) = args.split_first() else {
        eprintln!("usage: adroit-server driver codex --dir <dir> [--model <model>]");
        return 2;
    };
    let mut dir = None;
    let mut model = None;
    let mut first = 1;
    let mut permission_mode = None;
    let mut resume = None;
    let mut program = std::path::PathBuf::from(agent.as_str());
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        match (arg.as_str(), rest.next()) {
            ("--dir", Some(value)) => dir = Some(std::path::PathBuf::from(value)),
            ("--model", Some(value)) => model = Some(value.clone()),
            ("--program", Some(value)) => program = value.into(),
            ("--permission-mode", Some(value)) => permission_mode = Some(value.clone()),
            ("--resume", Some(value)) => resume = Some(value.clone()),
            ("--first", Some(value)) => match value.parse() {
                Ok(value) => first = value,
                Err(_) => {
                    eprintln!("adroit-server: --first takes a number");
                    return 2;
                }
            },
            _ => {
                eprintln!("adroit-server: unknown driver option {arg}");
                return 2;
            }
        }
    }
    let Some(dir) = dir else {
        eprintln!("adroit-server: a driver needs --dir");
        return 2;
    };
    if !matches!(agent.as_str(), "codex" | "pi" | "claude" | "opencode") {
        eprintln!("adroit-server: no driver for {agent} yet");
        return 2;
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("adroit-server: {error}");
            return 1;
        }
    };
    let driven = runtime.block_on(async {
        let (requests, out) = (tokio::io::stdin(), tokio::io::stdout());
        match agent.as_str() {
            "pi" => {
                adroit_drivers::run::pi(program, dir, model, resume, first, requests, out).await
            }
            "opencode" => {
                adroit_drivers::run::opencode(program, dir, model, resume, first, requests, out)
                    .await
            }
            "claude" => {
                let approver = std::env::current_exe()?;
                adroit_drivers::run::claude(
                    adroit_drivers::run::ClaudeSession {
                        program,
                        dir,
                        model,
                        permission_mode,
                        resume,
                        first,
                        approver,
                    },
                    requests,
                    out,
                )
                .await
            }
            _ => {
                adroit_drivers::run::codex(program, dir, model, resume, first, requests, out).await
            }
        }
    });
    match driven {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("adroit-server: {error}");
            1
        }
    }
}
