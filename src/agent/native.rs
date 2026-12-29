//! Desktop policy for Codex App Server. TurnForge owns open, validation and cleanup.
use super::Request;
use std::{path::PathBuf, time::Duration};
use turnforge::native::{Agent, Error, Probe, Scope, codex};

pub(super) fn agent(request: &Request) -> Result<Agent, Error> {
    let mut config = codex::Config::default();
    if let Some(choice) = &request.selection {
        config.model = Some(choice.model.clone());
        config.effort = choice.effort.clone();
    }
    config.program = request.program.clone();
    if request.plan {
        config.collaboration_mode = Some(codex::CollaborationMode::Plan);
    }
    config.mcp_servers = request.servers.clone();
    config.limits.setup = Duration::from_secs(20);
    config.limits.turn = Duration::from_secs(3600);
    config.limits.idle = Some(Duration::from_secs(300));
    config.sandbox = if request.access == super::NativeAccess::Full {
        codex::Sandbox::DangerFullAccess
    } else if request.access.writes() {
        codex::Sandbox::WorkspaceWrite
    } else {
        codex::Sandbox::ReadOnly
    };
    config.approval = if request.access.asks() {
        codex::ApprovalPolicy::OnRequest
    } else {
        codex::ApprovalPolicy::Never
    };
    Agent::codex(request.scope(), config)
}

pub(crate) fn discover(
    program: PathBuf,
    cwd: PathBuf,
    env: &crate::project_env::Env,
) -> anyhow::Result<Vec<crate::interaction::Model>> {
    let mut config = codex::Config::default();
    config.program = program;
    config.limits.setup = Duration::from_secs(12);
    let agent = Agent::codex(Scope::Account("probe"), config)?.with_environment(env)?;
    let Probe::Codex(models) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(agent.probe(&cwd))?
    else {
        anyhow::bail!("未取得 Codex 模型目录")
    };
    Ok(models
        .into_iter()
        .map(|m| crate::interaction::Model {
            model: m.model,
            display_name: m.display_name,
            efforts: m.efforts,
            default_effort: m.default_effort,
        })
        .collect())
}
