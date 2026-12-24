//! Who is in a group, and who may change that.
//!
//! The **base list** is signed by the group's creator, so a friend (or someone who gets between
//! you and a friend) can't slip a stranger into your list. Everyone pins the creator's node ID
//! when they join. Its signed bytes are the same as before 0.4, so older versions keep
//! accepting it.
//!
//! Beside it travel, each signed on its own and merged as a set (no "newest list wins"):
//! - the **charter** (creator-signed): who may invite: only the creator, the creator and people
//!   they appoint, or every member;
//! - **records**: an invite (signed by the inviter), a removal (signed by the creator or an
//!   appointed person), a leave (signed by the person leaving), and a re-admission (creator).
//!
//! The list in effect is the base list plus valid invites, minus valid removals and leaves.
//! The creator's node folds that back into a new base list on every sync, so older versions
//! catch up through the list they understand.
//!
//! Direct addresses (`addr`) are local conveniences and are not part of what is signed.

use crate::home::{Home, Member};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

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

/// Who may invite people.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    /// Only the group's creator.
    #[default]
    Owner,
    /// The creator and the people they appoint.
    Appointed,
    /// Every member.
    Everyone,
}

impl Policy {
    pub fn as_str(self) -> &'static str {
        match self {
            Policy::Owner => "owner",
            Policy::Appointed => "appointed",
            Policy::Everyone => "everyone",
        }
    }
    pub fn parse(s: &str) -> Result<Policy> {
        Ok(match s.trim() {
            "owner" => Policy::Owner,
            "appointed" => Policy::Appointed,
            "everyone" => Policy::Everyone,
            x => bail!("unknown setting `{x}` (owner, appointed or everyone)"),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Charter {
    pub version: u64,
    pub policy: Policy,
    /// Node IDs the creator appointed: they may invite (in `appointed` mode) and remove members
    /// (in any mode), but not the creator or each other.
    pub admins: Vec<String>,
    pub sig: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Add,
    Remove,
    Leave,
    Readmit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub kind: Kind,
    /// The member it is about.
    pub id: String,
    /// Their name (invites only).
    #[serde(default)]
    pub name: String,
    /// Who signed it.
    pub by: String,
    /// The base list version the signer held: a creator re-admission only undoes removals it
    /// had seen.
    pub base: u64,
    pub sig: String,
}

/// What a member chose to be called, signed by them. Kept apart from `records`, so that
/// versions which don't know it skip it; the creator signs the name into the list for them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Name {
    pub id: String,
    pub name: String,
    /// Higher replaces lower.
    pub version: u64,
    pub sig: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Extra {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charter: Option<Charter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub records: Vec<Record>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<Name>,
}

/// Records kept at most (a group is a handful of friends; this only stops a flood).
const MAX_RECORDS: usize = 2000;

fn charter_bytes(group: &str, c: &Charter) -> Vec<u8> {
    let mut a = c.admins.clone();
    a.sort();
    format!(
        "buddybackup-charter-v1\n{group}\n{}\n{}\n{}\n",
        c.version,
        c.policy.as_str(),
        a.join(",")
    )
    .into_bytes()
}

fn record_bytes(group: &str, r: &Record) -> Vec<u8> {
    let kind = match r.kind {
        Kind::Add => "add",
        Kind::Remove => "remove",
        Kind::Leave => "leave",
        Kind::Readmit => "readmit",
    };
    format!(
        "buddybackup-record-v1\n{group}\n{kind}\n{}\n{}\n{}\n{}\n",
        r.id,
        r.name.replace(['\n', '\t'], " "),
        r.by,
        r.base
    )
    .into_bytes()
}

fn name_bytes(group: &str, n: &Name) -> Vec<u8> {
    format!(
        "buddybackup-name-v1\n{group}\n{}\n{}\n{}\n",
        n.id,
        n.name.replace(['\n', '\t'], " "),
        n.version
    )
    .into_bytes()
}

fn check_sig(signer: &str, bytes: &[u8], sig: &str) -> Result<()> {
    let id: iroh::EndpointId = signer.parse().context("a signer id is damaged")?;
    let raw = hex::decode(sig).context("signature is not hex")?;
    let arr: [u8; 64] = raw
        .as_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("signature has the wrong length"))?;
    id.verify(bytes, &iroh::Signature::from_bytes(&arr))
        .map_err(|_| anyhow::anyhow!("bad signature"))
}

pub fn verify_charter(group: &str, c: &Charter) -> Result<()> {
    check_sig(group, &charter_bytes(group, c), &c.sig)
        .context("the group settings aren't signed by the group's creator")
}

pub fn verify_record(group: &str, r: &Record) -> Result<()> {
    check_sig(&r.by, &record_bytes(group, r), &r.sig).context("a group change has a bad signature")
}

/// Everything about the group in one place, as this node holds it.
#[derive(Debug, Clone)]
pub struct State {
    pub base: Vec<Member>,
    pub meta: GroupMeta,
    pub extra: Extra,
}

impl State {
    pub fn load(home: &Home) -> Option<State> {
        Some(State {
            meta: home.group_meta()?,
            base: home.group_base(),
            extra: home.group_extra(),
        })
    }
    pub fn creator(&self) -> &str {
        &self.meta.creator
    }
    pub fn policy(&self) -> Policy {
        self.extra
            .charter
            .as_ref()
            .map_or(Policy::Owner, |c| c.policy)
    }
    pub fn admins(&self) -> Vec<String> {
        self.extra
            .charter
            .as_ref()
            .map_or(vec![], |c| c.admins.clone())
    }

    /// Who is out: valid leaves and removals not undone by a later creator re-admission.
    pub fn removed(&self) -> HashSet<String> {
        let creator = self.creator();
        let admins = self.admins();
        let rs = &self.extra.records;
        let cancelled = |r: &Record| {
            rs.iter().any(|x| {
                x.kind == Kind::Readmit && x.by == creator && x.id == r.id && x.base > r.base
            })
        };
        let mut out: HashSet<String> = rs
            .iter()
            .filter(|r| r.id != creator && !cancelled(r))
            .filter(|r| match r.kind {
                Kind::Leave => r.by == r.id,
                Kind::Remove => r.by == creator,
                _ => false,
            })
            .map(|r| r.id.clone())
            .collect();
        // Appointed people remove others, but not the creator, each other, or after they left.
        let by_admins: Vec<String> = rs
            .iter()
            .filter(|r| {
                r.kind == Kind::Remove
                    && r.by != creator
                    && admins.contains(&r.by)
                    && !out.contains(&r.by)
                    && r.id != creator
                    && !admins.contains(&r.id)
                    && !cancelled(r)
            })
            .map(|r| r.id.clone())
            .collect();
        out.extend(by_admins);
        out
    }

    /// May `who` invite, given the members currently in effect?
    fn may_invite(&self, who: &str, current: &[Member]) -> bool {
        let member = current.iter().any(|m| m.id == who);
        who == self.creator()
            || match self.policy() {
                Policy::Owner => false,
                Policy::Appointed => member && self.admins().iter().any(|a| a == who),
                Policy::Everyone => member,
            }
    }

    /// The members in effect (no direct addresses).
    pub fn effective(&self) -> Vec<Member> {
        let gone = self.removed();
        let mut v: Vec<Member> = self
            .base
            .iter()
            .filter(|m| !gone.contains(&m.id))
            .map(|m| Member {
                addr: None,
                ..m.clone()
            })
            .collect();
        // Invites by someone who was themselves invited count once that person is in.
        loop {
            let mut grew = false;
            for r in self.extra.records.iter().filter(|r| r.kind == Kind::Add) {
                if gone.contains(&r.id) || v.iter().any(|m| m.id == r.id) {
                    continue;
                }
                if self.may_invite(&r.by, &v) {
                    v.push(Member {
                        id: r.id.clone(),
                        name: r.name.clone(),
                        addr: None,
                    });
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        for m in &mut v {
            if let Some(n) = self.extra.names.iter().find(|n| n.id == m.id) {
                m.name = n.name.clone();
            }
        }
        v
    }

    pub fn can_invite(&self, who: &str) -> bool {
        self.may_invite(who, &self.effective())
    }

    /// May `who` remove `target`? (Leaving is separate: anyone but the creator may leave.)
    pub fn can_remove(&self, who: &str, target: &str) -> bool {
        if target == who || target == self.creator() {
            return false;
        }
        let admins = self.admins();
        who == self.creator()
            || (admins.iter().any(|a| a == who)
                && !admins.iter().any(|a| a == target)
                && self.effective().iter().any(|m| m.id == who))
    }

    /// Take in another node's charter and records. Returns whether anything changed.
    fn merge_extra(&mut self, other: Extra) -> bool {
        let group = self.meta.creator.clone();
        let mut changed = false;
        if let Some(c) = other.charter {
            let newer = self
                .extra
                .charter
                .as_ref()
                .is_none_or(|cur| c.version > cur.version);
            if newer && verify_charter(&group, &c).is_ok() {
                self.extra.charter = Some(c);
                changed = true;
            }
        }
        for r in other.records {
            // Invites are capped against a flood; removals and leaves always get through.
            if r.kind == Kind::Add && self.extra.records.len() >= MAX_RECORDS {
                continue;
            }
            if !self.extra.records.iter().any(|x| x.sig == r.sig)
                && verify_record(&group, &r).is_ok()
            {
                self.extra.records.push(r);
                changed = true;
            }
        }
        for n in other.names {
            let old = self.extra.names.iter().position(|x| x.id == n.id);
            let newer = match old {
                Some(i) => n.version > self.extra.names[i].version,
                None => self.extra.names.len() < MAX_RECORDS,
            };
            if newer && check_sig(&n.id, &name_bytes(&group, &n), &n.sig).is_ok() {
                match old {
                    Some(i) => self.extra.names[i] = n,
                    None => self.extra.names.push(n),
                }
                changed = true;
            }
        }
        changed
    }

    /// Write it all, and the list in effect (keeping our own direct addresses).
    pub fn save(&self, home: &Home) -> Result<()> {
        let local = home.members();
        let mut eff = self.effective();
        for m in &mut eff {
            m.addr = local
                .iter()
                .find(|l| l.id == m.id)
                .and_then(|l| l.addr.clone());
        }
        home.save_group_base(&self.base)?;
        home.save_group_meta(&self.meta)?;
        home.save_group_extra(&self.extra)?;
        home.save_members(&eff)
    }
}

/// Take a group someone sent us: a newer base list if the pinned creator signed it, plus any
/// valid settings and records. Returns whether anything changed.
pub fn adopt(home: &Home, members: Vec<Member>, meta: GroupMeta, extra: Extra) -> Result<bool> {
    home.locked(|| {
        let Some(mut st) = State::load(home) else {
            bail!("this node hasn't joined a group yet");
        };
        ensure!(
            st.meta.creator == meta.creator,
            "that list is from a different group creator; ignoring it"
        );
        let mut changed = false;
        if meta.version > st.meta.version {
            verify(&meta, &members)?;
            st.base = members
                .into_iter()
                .map(|m| Member { addr: None, ..m })
                .collect();
            st.meta = meta;
            changed = true;
        }
        changed |= st.merge_extra(extra);
        if changed {
            let me = home.secret_key()?.public().to_string();
            if !st.effective().iter().any(|m| m.id == me) {
                // We were removed (or our own leave came back to us): carry on as a group of one.
                let name = home
                    .members()
                    .into_iter()
                    .find(|m| m.id == me)
                    .map_or("me".into(), |m| m.name);
                first_list(home, &name)?;
                return Ok(true);
            }
            st.save(home)?;
        }
        Ok(changed)
    })
}

/// Joining or recovering: take a whole group, rooted at `creator`, that must include `me`.
pub fn adopt_fresh(
    home: &Home,
    members: Vec<Member>,
    meta: GroupMeta,
    extra: Extra,
    creator: &str,
) -> Result<State> {
    home.locked(|| {
        ensure!(
            meta.creator == creator,
            "the list isn't from the group creator it should be from; refusing"
        );
        verify(&meta, &members)?;
        let mut st = State {
            base: members
                .into_iter()
                .map(|m| Member { addr: None, ..m })
                .collect(),
            meta,
            extra: Extra::default(),
        };
        st.merge_extra(extra);
        let me = home.secret_key()?.public().to_string();
        ensure!(
            st.effective().iter().any(|m| m.id == me),
            "the group doesn't list this node"
        );
        // A fresh start: forget any addresses from a group we were in before.
        home.save_members(&[])?;
        st.save(home)?;
        Ok(st)
    })
}

/// Recovery on a rebuilt machine: accept the group a friend holds, as long as its base list is
/// validly signed by the creator named in the recovery ticket, and it includes us.
pub fn adopt_recovered(
    home: &Home,
    members: Vec<Member>,
    meta: GroupMeta,
    extra: Extra,
    expect_creator: &str,
) -> Result<()> {
    adopt_fresh(home, members, meta, extra, expect_creator)
        .map(|_| ())
        .map_err(|e| {
            if format!("{e:#}").contains("doesn't list this node") {
                anyhow::anyhow!(
                    "the group doesn't list this node. Is the recovery phrase the right one?"
                )
            } else {
                e
            }
        })
}

fn sign_record(home: &Home, st: &State, kind: Kind, id: &str, name: &str) -> Result<Record> {
    Ok(make_record(
        &home.secret_key()?,
        &st.meta.creator,
        st.meta.version,
        kind,
        id,
        name,
    ))
}

fn make_record(
    key: &iroh::SecretKey,
    group: &str,
    base: u64,
    kind: Kind,
    id: &str,
    name: &str,
) -> Record {
    let mut r = Record {
        kind,
        id: id.to_string(),
        name: name.to_string(),
        by: key.public().to_string(),
        base,
        sig: String::new(),
    };
    r.sig = hex::encode(key.sign(&record_bytes(group, &r)).to_bytes());
    r
}

fn make_charter(
    key: &iroh::SecretKey,
    version: u64,
    policy: Policy,
    admins: Vec<String>,
) -> Charter {
    let mut c = Charter {
        version,
        policy,
        admins,
        sig: String::new(),
    };
    c.sig = hex::encode(
        key.sign(&charter_bytes(&key.public().to_string(), &c))
            .to_bytes(),
    );
    c
}

/// Creator only: edit the list in effect and sign it as the new base list. Anyone it brings
/// back after a removal or leave is re-admitted with a signed record.
pub fn change(home: &Home, f: impl FnOnce(&mut Vec<Member>) -> Result<()>) -> Result<State> {
    home.locked(|| {
        let mut st = State::load(home).context("this node has no group yet")?;
        let mut members = st.effective();
        f(&mut members)?;
        let version = st.meta.version + 1;
        let key = home.secret_key()?;
        let gone = st.removed();
        for m in members.iter().filter(|m| gone.contains(&m.id)) {
            let r = make_record(
                &key,
                &st.meta.creator.clone(),
                version,
                Kind::Readmit,
                &m.id,
                "",
            );
            st.extra.records.push(r);
        }
        st.meta = sign(home, version, &members)?;
        st.base = members;
        st.save(home)?;
        Ok(st)
    })
}

/// Change what friends call this node. The creator signs it into the list at once; anyone
/// else's signed name is passed on, and the creator signs it in when it arrives.
pub fn rename_self(home: &Home, name: &str) -> Result<State> {
    home.locked(|| {
        let mut st = State::load(home).context("this node has no group yet")?;
        let key = home.secret_key()?;
        let me = key.public().to_string();
        ensure!(
            !st.effective()
                .iter()
                .any(|m| m.id != me && m.name.eq_ignore_ascii_case(name)),
            "someone in your group is already called {name}"
        );
        let old = st.extra.names.iter().position(|n| n.id == me);
        let mut n = Name {
            id: me,
            name: name.to_string(),
            version: old.map_or(1, |i| st.extra.names[i].version + 1),
            sig: String::new(),
        };
        n.sig = hex::encode(key.sign(&name_bytes(st.creator(), &n)).to_bytes());
        match old {
            Some(i) => st.extra.names[i] = n,
            None => st.extra.names.push(n),
        }
        st.save(home)?;
        Ok(fold(home)?.unwrap_or(st))
    })
}

/// On the creator's node: sign what is in effect as the new base list, so older versions see it
/// too. Returns the new state if anything changed.
pub fn fold(home: &Home) -> Result<Option<State>> {
    home.locked(|| {
        let Some(mut st) = State::load(home) else {
            return Ok(None);
        };
        let me = home.secret_key()?.public().to_string();
        if st.meta.creator != me {
            return Ok(None);
        }
        // Co-sign removals made by appointed people, so they hold even if the creator later stops
        // appointing whoever made them (leaves are signed by the leaver and always hold).
        let key = home.secret_key()?;
        let mut endorsed = false;
        for id in st.removed() {
            let mine = st.extra.records.iter().any(|r| {
                r.id == id
                    && ((r.kind == Kind::Remove && r.by == me)
                        || (r.kind == Kind::Leave && r.by == id))
            });
            if !mine {
                let r = make_record(&key, &me, st.meta.version, Kind::Remove, &id, "");
                st.extra.records.push(r);
                endorsed = true;
            }
        }
        let names = |v: &[Member]| {
            let mut k: Vec<(String, String)> =
                v.iter().map(|m| (m.id.clone(), m.name.clone())).collect();
            k.sort();
            k
        };
        if names(&st.effective()) == names(&st.base) {
            if endorsed {
                st.save(home)?;
                return Ok(Some(st));
            }
            return Ok(None);
        }
        st.save(home)?;
        change(home, |_| Ok(())).map(Some)
    })
}

/// An invite redeemed on a node that isn't the creator's: a signed record, not a new base list.
pub fn add_by_invite(home: &Home, id: &str, name: &str) -> Result<State> {
    home.locked(|| {
    let mut st = State::load(home).context("this node has no group yet")?;
    let me = home.secret_key()?.public().to_string();
    ensure!(
        st.can_invite(&me),
        "you can't invite people to this group any more"
    );
    if st.removed().contains(id) {
        bail!("this person was removed from the group or left it; only the group's creator can bring them back");
    }
    if !st.effective().iter().any(|m| m.id == id) {
        let r = sign_record(home, &st, Kind::Add, id, name)?;
        st.extra.records.push(r);
        st.save(home)?;
    }
    Ok(st)
    })
}

/// Remove `target` (creator or an appointed person). The creator also drops them from the base
/// list and from the appointed people.
pub fn remove(home: &Home, target: &str) -> Result<State> {
    home.locked(|| {
        let st = State::load(home).context("this node has no group yet")?;
        let me = home.secret_key()?.public().to_string();
        ensure!(
            target != me,
            "you can't remove yourself; leave the group instead"
        );
        ensure!(
            target != st.creator(),
            "nobody can remove the group's creator"
        );
        ensure!(
            st.can_remove(&me, target),
            "only the group's creator{} can remove {}",
            if st.policy() == Policy::Owner && st.admins().is_empty() {
                ""
            } else {
                " and the people they appoint"
            },
            if st.admins().iter().any(|a| a == target) {
                "an appointed person (only the creator can)"
            } else {
                "people"
            }
        );
        let rec = sign_record(home, &st, Kind::Remove, target, "")?;
        if me == st.creator() {
            if let Some(mut c) = st
                .extra
                .charter
                .clone()
                .filter(|c| c.admins.iter().any(|a| a == target))
            {
                c.admins.retain(|a| a != target);
                set_charter(home, c.policy, c.admins)?;
            }
            let mut st = State::load(home).context("this node has no group yet")?;
            st.extra.records.push(rec);
            st.save(home)?;
            change(home, |v| {
                v.retain(|m| m.id != target);
                Ok(())
            })
        } else {
            let mut st = st;
            st.extra.records.push(rec);
            st.save(home)?;
            Ok(st)
        }
    })
}

/// Creator only: who may invite, and whom they appoint. Folds first, so nobody invited under
/// the old setting is lost when it changes.
pub fn set_charter(home: &Home, policy: Policy, mut admins: Vec<String>) -> Result<State> {
    home.locked(|| {
        let me = home.secret_key()?.public().to_string();
        let st = State::load(home).context("this node has no group yet")?;
        ensure!(
            st.creator() == me,
            "only the group's creator can change who may invite"
        );
        fold(home)?;
        let mut st = State::load(home).context("this node has no group yet")?;
        let eff = st.effective();
        admins.retain(|a| a != &me);
        admins.sort();
        admins.dedup();
        for a in &admins {
            ensure!(
                eff.iter().any(|m| &m.id == a),
                "only members can be appointed"
            );
        }
        let version = st.extra.charter.as_ref().map_or(1, |c| c.version + 1);
        let c = make_charter(&home.secret_key()?, version, policy, admins);
        st.extra.charter = Some(c);
        st.save(home)?;
        Ok(st)
    })
}

/// Leave the group: a record signed by this node, for the others. The caller hands it out,
/// then starts a group of one.
pub fn leave_record(home: &Home) -> Result<(State, Record)> {
    let st = State::load(home).context("this node isn't in a group")?;
    let me = home.secret_key()?.public().to_string();
    ensure!(
        st.creator() != me || st.effective().len() <= 1,
        "you created this group, so you can't leave it while others are in it. Remove the others first, or appoint people so the group can go on inviting and removing without you"
    );
    let r = sign_record(home, &st, Kind::Leave, &me, "")?;
    let mut out = st.clone();
    out.extra.records.push(r.clone());
    Ok((out, r))
}

pub fn first_list(home: &Home, name: &str) -> Result<()> {
    home.locked(|| {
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
        home.save_group_base(&members)?;
        home.save_group_extra(&Extra::default())?;
        home.save_group_meta(&meta)
    })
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

    /// The bytes a default group's list is signed over must never change: versions before 0.4
    /// verify exactly these.
    #[test]
    fn base_list_bytes_are_unchanged() {
        let members = vec![m("bbb", "Sam\tB"), m("aaa", "me")];
        assert_eq!(
            String::from_utf8(canonical("aaa", 7, &members)).unwrap(),
            "buddybackup-group-v1\naaa\n7\naaa\tme\nbbb\tSam B\n"
        );
    }

    struct G {
        keys: Vec<iroh::SecretKey>,
        st: State,
    }
    impl G {
        /// A group of `n` with key 0 as its creator, everyone in the base list.
        fn new(n: usize) -> G {
            let keys: Vec<iroh::SecretKey> = (0..n).map(|_| iroh::SecretKey::generate()).collect();
            let base: Vec<Member> = keys
                .iter()
                .enumerate()
                .map(|(i, k)| m(&k.public().to_string(), &format!("p{i}")))
                .collect();
            let creator = keys[0].public().to_string();
            let sig = keys[0].sign(&canonical(&creator, 1, &base));
            let meta = GroupMeta {
                creator,
                version: 1,
                sig: hex::encode(sig.to_bytes()),
            };
            G {
                keys,
                st: State {
                    base,
                    meta,
                    extra: Extra::default(),
                },
            }
        }
        fn id(&self, i: usize) -> String {
            self.keys[i].public().to_string()
        }
        fn rec(&self, by: usize, kind: Kind, id: &str) -> Record {
            make_record(
                &self.keys[by],
                &self.st.meta.creator,
                self.st.meta.version,
                kind,
                id,
                "new",
            )
        }
        fn give(&mut self, records: Vec<Record>) {
            self.st.merge_extra(Extra {
                records,
                ..Default::default()
            });
        }
        fn charter(&mut self, policy: Policy, admins: &[usize]) {
            let v = self.st.extra.charter.as_ref().map_or(1, |c| c.version + 1);
            let c = make_charter(
                &self.keys[0],
                v,
                policy,
                admins.iter().map(|&i| self.id(i)).collect(),
            );
            self.st.merge_extra(Extra {
                charter: Some(c),
                ..Default::default()
            });
        }
        fn has(&self, id: &str) -> bool {
            self.st.effective().iter().any(|m| m.id == id)
        }
    }

    #[test]
    fn only_a_member_can_say_what_they_are_called() {
        let mut g = G::new(3);
        let named = |g: &G, by: usize, of: usize, name: &str, version| {
            let mut n = Name {
                id: g.keys[of].public().to_string(),
                name: name.into(),
                version,
                sig: String::new(),
            };
            let bytes = name_bytes(&g.st.meta.creator, &n);
            n.sig = hex::encode(g.keys[by].sign(&bytes).to_bytes());
            Extra {
                names: vec![n],
                ..Default::default()
            }
        };
        let name_of = |g: &G, i: usize| {
            let id = g.id(i);
            g.st.effective()
                .into_iter()
                .find(|m| m.id == id)
                .unwrap()
                .name
        };
        let before = name_of(&g, 1);
        assert!(!g.st.merge_extra(named(&g, 2, 1, "forged", 1)));
        assert_eq!(name_of(&g, 1), before);
        assert!(g.st.merge_extra(named(&g, 1, 1, "attic", 2)));
        assert!(!g.st.merge_extra(named(&g, 1, 1, "older", 1)));
        assert_eq!(name_of(&g, 1), "attic");
    }

    #[test]
    fn owner_only_ignores_invites_by_members() {
        let mut g = G::new(3);
        let x = iroh::SecretKey::generate().public().to_string();
        g.give(vec![g.rec(1, Kind::Add, &x)]);
        assert!(!g.has(&x));
        assert!(g.st.can_invite(&g.id(0)) && !g.st.can_invite(&g.id(1)));
    }

    #[test]
    fn appointed_people_invite_and_two_at_once_both_count() {
        let mut g = G::new(4);
        g.charter(Policy::Appointed, &[1, 2]);
        let (x, y, z) = (
            iroh::SecretKey::generate().public().to_string(),
            iroh::SecretKey::generate().public().to_string(),
            iroh::SecretKey::generate().public().to_string(),
        );
        g.give(vec![
            g.rec(1, Kind::Add, &x),
            g.rec(2, Kind::Add, &y),
            g.rec(3, Kind::Add, &z),
        ]);
        assert!(g.has(&x) && g.has(&y), "both appointed invites count");
        assert!(!g.has(&z), "a member who isn't appointed can't invite");
    }

    #[test]
    fn everyone_mode_members_invite_but_cannot_remove() {
        let mut g = G::new(3);
        g.charter(Policy::Everyone, &[]);
        let x = iroh::SecretKey::generate();
        let xid = x.public().to_string();
        g.give(vec![g.rec(2, Kind::Add, &xid)]);
        assert!(g.has(&xid));
        // someone invited by an invitee counts once the invitee is in
        g.keys.push(x);
        let y = iroh::SecretKey::generate().public().to_string();
        g.give(vec![g.rec(3, Kind::Add, &y)]);
        assert!(g.has(&y));
        // removing someone, or "renaming" them with a second invite, does nothing
        let one = g.id(1);
        g.give(vec![g.rec(2, Kind::Remove, &one)]);
        let mut rename = g.rec(2, Kind::Add, &one);
        rename.name = "evil".into();
        rename.sig = hex::encode(
            g.keys[2]
                .sign(&record_bytes(&g.st.meta.creator, &rename))
                .to_bytes(),
        );
        g.give(vec![rename]);
        assert!(g
            .st
            .effective()
            .iter()
            .any(|m| m.id == one && m.name == "p1"));
    }

    #[test]
    fn removed_and_departed_members_lose_their_say() {
        let mut g = G::new(4);
        g.charter(Policy::Appointed, &[1]);
        let (two, three) = (g.id(2), g.id(3));
        // an appointed person removes a member; a member leaves
        g.give(vec![
            g.rec(1, Kind::Remove, &two),
            g.rec(3, Kind::Leave, &three),
        ]);
        assert!(!g.has(&two) && !g.has(&three));
        // the appointed person can't remove the creator or be removed by a member
        let (zero, one) = (g.id(0), g.id(1));
        g.give(vec![g.rec(1, Kind::Remove, &zero)]);
        assert!(g.has(&zero));
        // once they leave, their earlier removal no longer counts (the creator folds it in time)
        g.give(vec![g.rec(1, Kind::Leave, &one)]);
        assert!(!g.has(&one) && g.has(&two));
        // the creator can't "leave" by record
        g.give(vec![g.rec(0, Kind::Leave, &zero)]);
        assert!(g.has(&zero));
        // a removed person's invite is refused, even by a node that missed the removal at first
        g.charter(Policy::Everyone, &[]);
        let x = iroh::SecretKey::generate().public().to_string();
        g.give(vec![g.rec(3, Kind::Add, &x)]);
        assert!(!g.has(&x));
    }

    #[test]
    fn creator_readmits_only_over_removals_it_saw() {
        let mut g = G::new(3);
        let two = g.id(2);
        g.give(vec![g.rec(0, Kind::Remove, &two)]);
        assert!(!g.has(&two));
        // a re-admission signed on the same base version doesn't undo it ...
        g.give(vec![g.rec(0, Kind::Readmit, &two)]);
        assert!(!g.has(&two));
        // ... one signed after the creator's base list moved on does
        g.st.meta.version = 5;
        g.give(vec![g.rec(0, Kind::Readmit, &two)]);
        assert!(g.has(&two));
    }

    #[test]
    fn forged_settings_and_records_are_dropped() {
        let mut g = G::new(3);
        let stranger = iroh::SecretKey::generate();
        let c = make_charter(&stranger, 9, Policy::Everyone, vec![]);
        g.st.merge_extra(Extra {
            charter: Some(c),
            ..Default::default()
        });
        assert_eq!(
            g.st.policy(),
            Policy::Owner,
            "a charter not signed by the creator is ignored"
        );
        let mut r = g.rec(0, Kind::Remove, &g.id(1));
        r.id = g.id(2); // tampered after signing
        g.give(vec![r]);
        assert!(g.st.extra.records.is_empty());
        // a record from another group can't be replayed here
        let other = G::new(2);
        g.give(vec![other.rec(0, Kind::Remove, &g.id(1))]);
        assert!(g.has(&g.id(1)));
    }
}
