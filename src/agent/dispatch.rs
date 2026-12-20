//! Only explicit durable enqueue lives here. Agent::start claims the expected head.
use std::path::Path;
use turnforge::{Harness, Key, State, native::Error};

#[cfg(test)]
pub(crate) fn identity(program: &Path, agent: &str, args: &[String]) -> String {
    use turnforge::native::{Agent, Scope};
    Agent::acp(
        Scope::LegacyForgeDesk,
        agent,
        program.into(),
        args.to_vec(),
        Default::default(),
    )
    .unwrap()
    .profile()
    .to_owned()
}

pub fn enqueue(db: &Path, key: &Key, profile: &str, id: &str, input: &str) -> Result<(), Error> {
    let state = Harness::open(db)?.enqueue(key, profile, id, input)?;
    if state != State::Queued {
        return Err(Error::QueueChanged);
    }
    Ok(())
}
