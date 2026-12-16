//! Ownership during a supervised launch. A running child's files can change
//! without changing the bots it is already serving.
use std::collections::BTreeMap;
use std::path::Path;

use super::credentials::{credentials, launch_profile, Fingerprints, ProfileFiles};
use super::served::named_homes;
use super::LockCheck;

pub(super) const UNREADABLE: &str = "its settings could not be read";
pub(super) const CONFLICT: &str = "another profile holds the same bot credential; see \
    `reformed gateway migrate --multiplex --dry-run`";

type Bot = (&'static str, u64);

pub(super) struct LaunchClaims {
    fingerprints: Fingerprints,
    active: BTreeMap<String, Vec<Bot>>,
}

impl LaunchClaims {
    pub(super) fn new() -> Self {
        Self {
            fingerprints: Fingerprints::random(),
            active: BTreeMap::new(),
        }
    }

    pub(super) fn configure(&mut self, default: &hermes_config::config::GatewayConfig) {
        let files = ProfileFiles {
            config: default.clone(),
            env: BTreeMap::new(),
        };
        self.active
            .insert("default".into(), self.bots("default", &files));
    }

    fn bots(&self, name: &str, files: &ProfileFiles) -> Vec<Bot> {
        credentials(name, files, &mut Vec::new())
            .into_iter()
            .map(|(bot, value)| (bot.platform, self.fingerprints.of(bot.platform, &value)))
            .collect()
    }

    pub(super) fn reserve(
        &mut self,
        root: &Path,
        name: &str,
        home: &Path,
        lock: &LockCheck,
    ) -> Result<(), &'static str> {
        let files = launch_profile(name, home).ok_or(UNREADABLE)?;
        let requested = self.bots(name, &files);
        if requested.is_empty() {
            self.active.insert(name.into(), requested);
            return Ok(());
        }
        let overlaps = |bots: &[Bot]| bots.iter().any(|bot| requested.contains(bot));
        if self.active.values().any(|bots| overlaps(bots)) {
            return Err(CONFLICT);
        }
        // Only independent gateways lack a snapshot of their last launch.
        // The user may have added another profile since supervisor startup.
        let peers =
            named_homes(root, &mut Vec::new()).map_err(|_| "the profile list could not be read")?;
        for (peer, path) in &peers {
            if peer != name && !self.active.contains_key(peer) && lock(path).is_some() {
                let other = launch_profile(peer, path)
                    .ok_or("a running profile's settings could not be read")?;
                if overlaps(&self.bots(peer, &other)) {
                    return Err(CONFLICT);
                }
            }
        }
        self.active.insert(name.into(), requested);
        Ok(())
    }

    pub(super) fn release(&mut self, name: &str) {
        self.active.remove(name);
    }
}
