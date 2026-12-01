//! Who may do what over the control API. The admin token may do everything; a musician's link
//! only reads and changes that musician's own monitor mix; the stage link plays and edits
//! the setlists. Both may read the tuners. Every command from a client passes [`run`] on the
//! session's thread, so the rules hold for the web UI, scripts and anything else alike.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Session;
use crate::api::events::Meters;
use crate::api::mix::MixCommand;
use crate::api::project::ProjectCommand;
use crate::api::setlist::SetlistCommand;
use crate::api::transport::TransportCommand;
use crate::api::{self, ApiError, Command, Event, TrackRef, snapshot};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Scope {
    /// Everything, including opening and saving files.
    Admin,
    /// One musician's monitor mix ("MON Drummer" for `Drummer`), found by name so the link
    /// keeps working after the project is opened again.
    Musician { musician: String },
    /// The stage tablet: play/stop and the setlists, which it may also edit.
    Stage,
}

impl Scope {
    pub fn is_admin(&self) -> bool {
        matches!(self, Self::Admin)
    }

    /// What a client with this scope hears of `event`: `None` when nothing, the event itself
    /// or a narrowed copy otherwise.
    pub fn event(&self, event: &Event) -> Option<Event> {
        match (self, event) {
            (Self::Admin, e) => Some(e.clone()),
            (Self::Musician { musician }, Event::Meters(m)) => Some(Event::Meters(Meters {
                master: (0.0, 0.0),
                tracks: Vec::new(),
                mixes: m
                    .mixes
                    .iter()
                    .filter(|t| t.musician.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(musician)))
                    .cloned()
                    .collect(),
            })),
            (Self::Musician { .. }, Event::ProjectChanged { .. } | Event::Tuner(_)) => Some(event.clone()),
            (
                Self::Stage,
                Event::Transport(_)
                | Event::Setlist(_)
                | Event::Health(_)
                | Event::ProjectChanged { .. }
                | Event::Tuner(_),
            ) => Some(event.clone()),
            _ => None,
        }
    }
}

fn denied(scope: &Scope) -> ApiError {
    match scope {
        Scope::Admin => ApiError::forbidden("not allowed"),
        Scope::Musician { musician } => {
            ApiError::forbidden(format!("this link only reaches the monitor mix of {musician}"))
        }
        Scope::Stage => {
            ApiError::forbidden("the stage link reaches the setlists and play/stop; the rest needs the admin token")
        }
    }
}

/// The track of `musician`'s mix.
fn own_mix(session: &Session, musician: &str) -> Result<scythe_core::TrackId, ApiError> {
    session
        .project
        .monitor_mixes()
        .into_iter()
        .find(|m| m.musician.eq_ignore_ascii_case(musician))
        .map(|m| m.track)
        .ok_or_else(|| ApiError::not_found(format!("this project has no monitor mix for {musician}")))
}

fn check_mix(session: &Session, scope: &Scope, musician: &str, mix: &TrackRef) -> Result<(), ApiError> {
    let own = own_mix(session, musician)?;
    match mix.track(&session.project) {
        Ok(id) if id == own => Ok(()),
        _ => Err(denied(scope)),
    }
}

/// The little a restricted client needs on connecting, in place of the snapshot.
fn lite_snapshot(session: &Session, scope: &Scope) -> Value {
    json!({
        "revision": session.revision(),
        "name": session.project.name(),
        "transport": snapshot::transport(session),
        "access": scope,
    })
}

/// Runs `command` for a client with `scope`: refused when the scope does not allow it, and
/// with answers narrowed to what the scope may see.
pub fn run(session: &mut Session, scope: &Scope, command: Command) -> Result<Value, ApiError> {
    let musician = match scope {
        Scope::Admin => return api::execute(session, command),
        Scope::Musician { musician } => Some(musician.as_str()),
        Scope::Stage => None,
    };
    if matches!(command, Command::Project(ProjectCommand::Snapshot)) {
        return Ok(lite_snapshot(session, scope));
    }
    if let Some(musician) = musician {
        let allowed = match &command {
            Command::Mix(MixCommand::List) => {
                let own = own_mix(session, musician).ok();
                let mixes = api::mix::list(&session.project).into_iter().filter(|m| Some(m.id) == own.map(|t| t.0));
                return Ok(api::json(mixes.collect::<Vec<_>>()));
            }
            Command::Mix(
                MixCommand::Get { mix }
                | MixCommand::Level { mix, .. }
                | MixCommand::Pan { mix, .. }
                | MixCommand::Mute { mix, .. }
                | MixCommand::MoreMe { mix, .. }
                | MixCommand::Volume { mix, .. }
                | MixCommand::Click { mix, .. },
            ) => {
                check_mix(session, scope, musician, mix)?;
                true
            }
            Command::Transport(TransportCommand::State)
            | Command::Setlist(SetlistCommand::Status)
            | Command::Tuner(_) => true,
            _ => false,
        };
        if !allowed {
            return Err(denied(scope));
        }
        return api::execute(session, command);
    }
    let allowed = match &command {
        Command::Transport(
            TransportCommand::Play
            | TransportCommand::Stop
            | TransportCommand::State
            | TransportCommand::Health
            | TransportCommand::Performance { .. },
        ) => true,
        // Whether markers run actions is the session's set-up, not the set's.
        Command::Setlist(SetlistCommand::MarkerActions { .. }) => false,
        Command::Setlist(_) => true,
        Command::Tuner(_) => true,
        // What it edits on stage has to outlast a restart, but only in the project's own file.
        Command::Project(ProjectCommand::Save { path: None }) => true,
        _ => false,
    };
    if !allowed {
        return Err(denied(scope));
    }
    api::execute(session, command)
}

/// The `access.*` commands, which the server answers itself (the links live there, not in the
/// session); all but `access.whoami` need the admin token. A link's `path` is the page it opens
/// with its token; `urls` are that page at the addresses phones on the network can reach,
/// which is what its QR code holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "cmd", deny_unknown_fields)]
pub enum AccessCommand {
    /// The caller's role.
    #[serde(rename = "access.whoami")]
    Whoami,
    /// Every access link, with the addresses this server is reached at (`origins`).
    #[serde(rename = "access.list")]
    List,
    /// A new link for a musician's monitor mix or for the stage tablet (the setlist).
    #[serde(rename = "access.create")]
    Create {
        /// `musician` or `stage`.
        role: String,
        /// Whose monitor mix, for a musician's link (as in `mix.create`).
        #[serde(default)]
        musician: Option<String>,
        /// What to call the link, such as "Drummer's phone".
        #[serde(default)]
        name: Option<String>,
    },
    /// Renames a link, or points a musician's link at another musician's mix.
    #[serde(rename = "access.update")]
    Update {
        id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        musician: Option<String>,
    },
    /// A new token for the link; the old one stops working (a lost phone).
    #[serde(rename = "access.renew")]
    Renew { id: String },
    /// Deletes the link; its token stops working.
    #[serde(rename = "access.delete")]
    Delete { id: String },
}
