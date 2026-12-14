use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub mod jobs;
pub mod resources;

/// Partition and QoS are independent even when the site gives them the same name.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShellProfile {
    pub partition: String,
    pub qos: String,
    pub cpus: u32,
    pub gpus: Option<u32>,
    pub time: String,
}

pub fn debug_profiles() -> BTreeMap<String, ShellProfile> {
    [("cpudebug", None), ("gpudebug", Some(1))]
        .into_iter()
        .map(|(name, gpus)| {
            let profile = ShellProfile {
                partition: name.into(),
                qos: name.into(),
                cpus: 4,
                gpus,
                time: "00:30:00".into(),
            };
            (name.into(), profile)
        })
        .collect()
}
