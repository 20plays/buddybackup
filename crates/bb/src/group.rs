//! The group's member list is signed by the group's creator, so a friend (or someone who
//! gets between you and a friend) can't slip a stranger into your list. Everyone pins the
//! creator's node ID when they join and accepts only newer lists signed by that key.
//! Only the creator can invite or remove members.
//!
//! Direct addresses (`addr`) are local conveniences and are not part of what is signed.

use crate::home::{Home, Member};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupMeta {
    /// Node ID of the group's creator (the only key that may sign the list).
    pub creator: String,
    pub version: u64,
    /// Hex ed25519 signature over `canonical(creator, version, members)`.
    pub sig: String,
}

pub fn canonical(creator: &str, version: u64, members: &[Member]) -> Vec<u8> {
    let mut m: Vec<&Member> = members.iter().collect();
    m.sort_by(|a, b| a.id.cmp(&b.id));
    let mut out = format!("buddybackup-group-v1\n{creator}\n{version}\n");
    for x in m {
        out.push_str(&format!(
            "{}\t{}\n",
            x.id,
            x.name.replace(['\n', '\t'], " ")
        ));
    }
    out.into_bytes()
}

/// Sign a list as the creator. Fails on any machine that isn't the creator.
pub fn sign(home: &Home, version: u64, members: &[Member]) -> Result<GroupMeta> {
    let key = home.secret_key()?;
    let me = key.public().to_string();
    let creator = home
        .group_meta()
        .map(|m| m.creator)
        .unwrap_or_else(|| me.clone());
    ensure!(
        creator == me,
        "only the group's creator can change who is in it"
    );
    let sig = key.sign(&canonical(&creator, version, members));
    Ok(GroupMeta {
        creator,
        version,
        sig: hex::encode(sig.to_bytes()),
    })
}

pub fn verify(meta: &GroupMeta, members: &[Member]) -> Result<()> {
    let id: iroh::EndpointId = meta
        .creator
        .parse()
        .context("the group's creator id is damaged")?;
    let raw = hex::decode(&meta.sig).context("signature is not hex")?;
    let arr: [u8; 64] = raw
        .as_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("signature has the wrong length"))?;
    id.verify(
        &canonical(&meta.creator, meta.version, members),
        &iroh::Signature::from_bytes(&arr),
    )
    .map_err(|_| {
        anyhow::anyhow!("the member list isn't signed by the group's creator; ignoring it")
    })?;
    ensure!(
        members.iter().any(|m| m.id == meta.creator),
        "the creator is missing from their own list"
    );
    Ok(())
}

/// Take a list someone sent us, if it is validly signed by our pinned creator and newer than
/// ours. Returns whether anything changed. Our own direct addresses are kept.
pub fn adopt(home: &Home, mut members: Vec<Member>, meta: GroupMeta) -> Result<bool> {
    verify(&meta, &members)?;
    if let Some(cur) = home.group_meta() {
        ensure!(
            cur.creator == meta.creator,
            "that list is from a different group creator; ignoring it"
        );
        if meta.version <= cur.version {
            return Ok(false);
        }
    } else {
        bail!("this node hasn't joined a group yet");
    }
    let local = home.members();
    for m in &mut members {
        if let Some(l) = local.iter().find(|l| l.id == m.id) {
            m.addr = l.addr.clone();
        }
    }
    home.save_members(&members)?;
    home.save_group_meta(&meta)?;
    Ok(true)
}

/// Recovery on a rebuilt machine: accept the list a friend holds, as long as it is validly
/// signed by the creator named in the recovery ticket, and includes us.
pub fn adopt_recovered(
    home: &Home,
    members: Vec<Member>,
    meta: GroupMeta,
    expect_creator: &str,
) -> Result<()> {
    ensure!(
        meta.creator == expect_creator,
        "the friend's list isn't from the group creator named in the ticket; refusing"
    );
    verify(&meta, &members)?;
    let me = home.secret_key()?.public().to_string();
    ensure!(
        members.iter().any(|m| m.id == me),
        "the group doesn't list this node. Is the recovery phrase the right one?"
    );
    home.save_members(&members)?;
    home.save_group_meta(&meta)
}

/// Creator only: add or drop a member and re-sign.
pub fn change(
    home: &Home,
    f: impl FnOnce(&mut Vec<Member>) -> Result<()>,
) -> Result<(Vec<Member>, GroupMeta)> {
    let mut members = home.members();
    f(&mut members)?;
    let version = home.group_meta().map_or(0, |m| m.version) + 1;
    let meta = sign(home, version, &members)?;
    home.save_members(&members)?;
    home.save_group_meta(&meta)?;
    Ok((members, meta))
}

pub fn first_list(home: &Home, name: &str) -> Result<()> {
    let me = home.secret_key()?.public().to_string();
    let members = vec![Member {
        id: me.clone(),
        name: name.to_string(),
        addr: None,
    }];
    let version = home
        .group_meta()
        .filter(|m| m.creator == me)
        .map_or(1, |m| m.version + 1);
    let meta = sign_fresh(home, version, &members)?;
    home.save_members(&members)?;
    home.save_group_meta(&meta)
}

fn sign_fresh(home: &Home, version: u64, members: &[Member]) -> Result<GroupMeta> {
    let key = home.secret_key()?;
    let creator = key.public().to_string();
    let sig = key.sign(&canonical(&creator, version, members));
    Ok(GroupMeta {
        creator,
        version,
        sig: hex::encode(sig.to_bytes()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn m(id: &str, name: &str) -> Member {
        Member {
            id: id.into(),
            name: name.into(),
            addr: None,
        }
    }
    #[test]
    fn a_signed_list_verifies_and_tampering_does_not() {
        let key = iroh::SecretKey::generate();
        let id = key.public().to_string();
        let members = vec![m(&id, "me"), m("bbb", "friend")];
        let sig = key.sign(&canonical(&id, 3, &members));
        let meta = GroupMeta {
            creator: id.clone(),
            version: 3,
            sig: hex::encode(sig.to_bytes()),
        };
        assert!(verify(&meta, &members).is_ok());
        let mut evil = members.clone();
        evil.push(m("ccc", "stranger"));
        assert!(verify(&meta, &evil).is_err());
        let mut newer = meta.clone();
        newer.version = 4;
        assert!(verify(&newer, &members).is_err());
        // a list signed by someone else, claiming our creator, fails
        let other = iroh::SecretKey::generate();
        let forged = GroupMeta {
            creator: id,
            version: 3,
            sig: hex::encode(
                other
                    .sign(&canonical(&meta.creator, 3, &members))
                    .to_bytes(),
            ),
        };
        assert!(verify(&forged, &members).is_err());
    }
}
