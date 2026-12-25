//! Each path is a multi-value register. A deletion has a clock, just like a write.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type Settings = BTreeMap<String, Vec<Version>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    clock: BTreeMap<Uuid, u64>,
    pub text: Option<String>,
    pub builtin: Option<String>,
}

impl Version {
    pub fn edit(
        actor: Uuid,
        parents: &[Self],
        text: Option<String>,
        builtin: Option<String>,
    ) -> Self {
        let mut clock = BTreeMap::new();
        for version in parents {
            for (&id, &n) in &version.clock {
                let value = clock.entry(id).or_insert(0);
                *value = n.max(*value);
            }
        }
        *clock.entry(actor).or_default() += 1;
        Self { clock, text, builtin }
    }

    fn covers(&self, other: &Self) -> bool {
        other.clock.iter().all(|(id, n)| self.clock.get(id) >= Some(n))
    }

    pub fn merge(self, heads: &mut Vec<Self>) -> Result<(), String> {
        if self.clock.is_empty() || self.clock.values().any(|&n| n == 0 || n >= i64::MAX as u64) {
            return Err("Invalid Ed revision".into());
        }
        for head in heads.iter() {
            if head.covers(&self) {
                if head.clock == self.clock && head != &self {
                    return Err("Inconsistent Ed revision".into());
                }
                return Ok(());
            }
        }
        heads.retain(|head| !self.covers(head));
        heads.push(self);
        heads.sort_by(|a, b| a.clock.cmp(&b.clock));
        Ok(())
    }
}
