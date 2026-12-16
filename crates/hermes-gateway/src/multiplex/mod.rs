//! One gateway serving several profiles (`gateway.multiplex_profiles`): which profiles the default
//! profile's gateway would serve, the `gateway.profile_routes` that send chats to another profile,
//! and the read-only plan `reformed gateway migrate --multiplex --dry-run` prints.
//!
//! With the setting on, the default profile's gateway also supervises one child gateway process
//! for each served named profile ([`Supervisor`]), each started with a cleared environment
//! ([`child_env`]), so one profile's secrets never reach another's process. Planning reads files
//! only: no `.env` is loaded into the process environment, and credentials are compared by keyed
//! fingerprint and never printed.

mod admission;
mod child;
mod control;
mod credentials;
mod output;
mod plan;
mod routes;
mod served;
mod supervisor;
#[cfg(test)]
mod tests;

pub use child::{
    child_command, child_env, dotenv_keys, input_closed, is_ready_line, ready_line,
    supervisor_token, CHILD_ENV_ALLOW, SUPERVISOR_TOKEN_VAR,
};
pub use control::{
    park, read_status, request_restart, take_restart_request, unpark, ChildState, ChildrenStatus,
    CHILDREN_FILE, RESTART_MARKER,
};
pub use credentials::{BotCredential, Fingerprints, BOT_CREDENTIALS};
pub use output::{PlanStatus, NOT_READ};
pub use plan::{plan_migration, supervisor_holds, MigrationPlan};
pub use routes::{match_profile_route, parse_profile_routes, ProfileRoute};
pub use served::{
    profile_is_parked, profile_is_standalone, profiles_to_serve, ServedSet, PARKED_MARKER,
};
pub use supervisor::{backoff_delay, LockCheck, Supervisor, SupervisorConfig};
