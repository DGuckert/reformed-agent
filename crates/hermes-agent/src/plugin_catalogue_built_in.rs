// Catalogue plugins already built in.
// Split from `plugin_catalogue.rs`; included into the same module.

/// Catalogue plugins Reformed Agent already has built in: the catalogue's
/// name, what Reformed Agent has, and the source file that has it, from the
/// workspace root.
const BUILT_IN: &[(&str, &str, &str)] = &[
    (
        "byterover",
        "the ByteRover memory provider",
        "crates/hermes-agent/src/memory_plugins/byterover.rs",
    ),
    (
        "dingtalk",
        "the DingTalk gateway platform",
        "crates/hermes-gateway/src/platforms/dingtalk.rs",
    ),
    (
        "feishu",
        "the Feishu / Lark gateway platform",
        "crates/hermes-gateway/src/platforms/feishu.rs",
    ),
    (
        "hindsight",
        "the Hindsight memory provider",
        "crates/hermes-agent/src/memory_plugins/hindsight.rs",
    ),
    (
        "holographic",
        "its own holographic memory provider",
        "crates/hermes-agent/src/memory_plugins/holographic.rs",
    ),
    (
        "homeassistant",
        "the Home Assistant gateway platform",
        "crates/hermes-gateway/src/platforms/homeassistant.rs",
    ),
    (
        "honcho",
        "the Honcho memory provider",
        "crates/hermes-agent/src/memory_plugins/honcho.rs",
    ),
    (
        "mem0",
        "the Mem0 memory provider",
        "crates/hermes-agent/src/memory_plugins/mem0.rs",
    ),
    (
        "openviking",
        "the OpenViking memory provider",
        "crates/hermes-agent/src/memory_plugins/openviking.rs",
    ),
    (
        "qqbot",
        "the QQ Bot gateway platform",
        "crates/hermes-gateway/src/platforms/qqbot.rs",
    ),
    (
        "retaindb",
        "the RetainDB memory provider",
        "crates/hermes-agent/src/memory_plugins/retaindb.rs",
    ),
    (
        "singularity",
        "the Singularity/Apptainer terminal backend",
        "crates/hermes-environments/src/singularity.rs",
    ),
    (
        "spotify",
        "the Spotify tools",
        "crates/hermes-tools/src/tools/spotify.rs",
    ),
    (
        "supermemory",
        "the Supermemory memory provider",
        "crates/hermes-agent/src/memory_plugins/supermemory.rs",
    ),
    (
        "wecom",
        "the WeCom gateway platform",
        "crates/hermes-gateway/src/platforms/wecom.rs",
    ),
    (
        "weixin",
        "the Weixin gateway platform",
        "crates/hermes-gateway/src/platforms/weixin.rs",
    ),
];
