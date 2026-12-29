use std::process::ExitCode;

use anyhow::{Context, Result};
use vaneck::hook_config::{self, Agent, Outcome, Status};
use vaneck::{app, hook, paths};

const USAGE: &str = "\
Usage:
  VanEck                 run the menu bar app
  VanEck hooks install   add the hook to Claude Code and Codex
  VanEck hooks check     show whether the hook is installed
  VanEck hooks remove    take the hook out again
  VanEck --hook          answer a UserPromptSubmit event (used by the hook)";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let result = match arguments[..] {
        ["--hook"] => {
            answer_hook();
            Ok(())
        }
        ["hooks", action @ ("install" | "check" | "remove")] => configure_hooks(action),
        ["--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        [] => run_app(),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("VanEck: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run_app() -> Result<()> {
    let home = paths::home().context("HOME is not set")?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let contents = executable.ancestors().nth(2).context("not inside an app")?;
    let model = contents.join("Resources/Gaze.mlmodelc");
    anyhow::ensure!(
        model.exists(),
        "the gaze model is missing; run VanEck.app built by build.sh"
    );
    app::run(&home, model)
}

fn answer_hook() {
    let output = paths::home().and_then(|home| hook::run(std::io::stdin(), &paths::socket(&home)));
    if let Some(output) = output {
        println!("{output}");
    }
}

fn configure_hooks(action: &str) -> Result<()> {
    let home = paths::home().context("HOME is not set")?;
    let command = hook_config::command(&std::env::current_exe()?.canonicalize()?)?;
    let mut failed = None;
    for agent in hook_config::agents(&home) {
        match describe(action, &agent, &command) {
            Ok(line) => println!("{}: {line}", agent.name),
            Err(error) => {
                eprintln!("{}: {error:#}", agent.name);
                failed = Some(agent.name);
            }
        }
    }
    match failed {
        Some(name) => anyhow::bail!("{action} did not finish for {name}"),
        None => Ok(()),
    }
}

fn describe(action: &str, agent: &Agent, command: &str) -> Result<String> {
    let outcome = match action {
        "install" => hook_config::install(agent, command)?,
        "remove" => hook_config::remove(agent)?,
        _ => {
            return Ok(match hook_config::status(agent, command)? {
                Status::NoAgent => "not found on this Mac".into(),
                Status::Missing => "hook not installed".into(),
                Status::Installed => "hook installed".into(),
                Status::Other(other) => format!("hook runs another copy: {other}"),
            });
        }
    };
    Ok(match (action, outcome) {
        (_, Outcome::NoAgent) => "not found on this Mac".into(),
        ("install", Outcome::Changed) if agent.name == "Codex" => {
            "hook installed; run /hooks in Codex to trust it".into()
        }
        ("install", Outcome::Changed) => "hook installed".into(),
        ("install", Outcome::AlreadyDone) => "hook was already installed".into(),
        (_, Outcome::Changed) => "hook removed".into(),
        (_, Outcome::AlreadyDone) => "there was no hook to remove".into(),
    })
}
