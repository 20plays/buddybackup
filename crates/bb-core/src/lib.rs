//! buddybackup core: plugin manifests, snapshots, encryption, store, restore.

pub mod changes;
pub mod crypto;
pub mod exec;
pub mod files;
pub mod manifest;
pub mod ops;
pub mod recovery;
pub mod restore;
pub mod snapshot;
pub mod store;

pub use manifest::Manifest;

/// Built-in plugin manifests, embedded in the binary.
pub fn builtin_plugin(name: &str) -> Option<&'static str> {
    match name {
        "vaultwarden" => Some(include_str!("../../../plugins/vaultwarden.toml")),
        "vaultwarden-postgres" => Some(include_str!("../../../plugins/vaultwarden-postgres.toml")),
        "vaultwarden-mysql" => Some(include_str!("../../../plugins/vaultwarden-mysql.toml")),
        "keepassxc" => Some(include_str!("../../../plugins/keepassxc.toml")),
        "forgejo" => Some(include_str!("../../../plugins/forgejo.toml")),
        "gitea" => Some(include_str!("../../../plugins/gitea.toml")),
        "onepassword" => Some(include_str!("../../../plugins/onepassword.toml")),
        "github" => Some(include_str!("../../../plugins/github.toml")),
        _ => None,
    }
}

pub fn builtin_plugin_names() -> &'static [&'static str] {
    &[
        "vaultwarden",
        "vaultwarden-postgres",
        "vaultwarden-mysql",
        "keepassxc",
        "forgejo",
        "gitea",
        "onepassword",
        "github",
        "files",
    ]
}
