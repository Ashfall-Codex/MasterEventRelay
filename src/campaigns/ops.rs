use rusqlite::Connection;
use serde_json::{json, Value};

use super::access::{allows, Action, Role};
use super::model::{self, Follow};
use super::rules::{self, Rejection};
use super::store::{self, XpWrite};
use crate::accounts::MAX_DOCUMENT_SIZE;

const MAX_OWNED_CAMPAIGNS: i64 = 5;
const MAX_MEMBERS: usize = 100;
const MAX_SHEETS_PER_MEMBER: usize = 10;
const MAX_ACTIVE_INVITES: usize = 20;
const MAX_INVITE_USES: i64 = 100;
const MAX_INVITE_HOURS: i64 = 24 * 30;
const MAX_NAME_LENGTH: usize = 128;
const MAX_DESCRIPTION_LENGTH: usize = 2000;
const MAX_REASON_LENGTH: usize = 256;
const MAX_REQUEST_KEY_LENGTH: usize = 64;
const MAX_XP_DELTA: i64 = 100_000;
const MAX_XP_TOTAL: i64 = 1_000_000;
const XP_LOG_LIMIT: i64 = 200;
const VAULT_XP_REASON: &str = "Reprise du coffre";
const VAULT_XP_KEY: &str = "vault";
const HOUR_MS: i64 = 3_600_000;

#[derive(Debug, PartialEq)]
pub enum Refusal {
    /// Campagne ou fiche inexistante, ou que ce compte n'a pas à connaître.
    NotFound,
    Forbidden,
    Conflict(&'static str),
    Invalid(Rejection),
}

pub type Outcome<T> = rusqlite::Result<Result<T, Refusal>>;

/// Pose un champ sur une vue JSON. Sans effet si la vue n'est pas un objet.
pub fn put(view: &mut Value, key: &str, value: Value) {
    if let Value::Object(fields) = view {
        fields.insert(key.to_owned(), value);
    }
}

fn invalid(code: &'static str) -> Refusal {
    Refusal::Invalid(Rejection::new(code))
}

macro_rules! check {
    ($outcome:expr) => {
        match $outcome {
            Ok(value) => value,
            Err(refusal) => return Ok(Err(refusal)),
        }
    };
}

macro_rules! require {
    ($condition:expr, $refusal:expr) => {
        if !$condition {
            return Ok(Err($refusal));
        }
    };
}

struct Access {
    campaign: store::Campaign,
    role: Role,
}

fn enter(conn: &Connection, actor: &str, campaign_id: &str, action: Action) -> Outcome<Access> {
    let Some(role) = store::role_of(conn, campaign_id, actor)? else {
        return Ok(Err(Refusal::NotFound));
    };
    let Some(mut campaign) = store::campaign(conn, campaign_id)? else {
        return Ok(Err(Refusal::NotFound));
    };
    require!(allows(role, action), Refusal::Forbidden);
    model::refresh(conn, &mut campaign)?;
    Ok(Ok(Access { campaign, role }))
}

fn enter_sheet(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    sheet_id: &str,
    action: impl Fn(bool) -> Action,
) -> Outcome<(Access, store::Sheet)> {
    let access = check!(enter(conn, actor, campaign_id, Action::View)?);
    let Some(sheet) = store::sheet(conn, campaign_id, sheet_id)? else {
        return Ok(Err(Refusal::NotFound));
    };
    let own = sheet.account == actor;
    require!(
        allows(access.role, Action::ReadSheet { own }),
        Refusal::NotFound
    );
    require!(allows(access.role, action(own)), Refusal::Forbidden);
    Ok(Ok((access, sheet)))
}

fn clean_name(name: &str) -> Result<String, Refusal> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_LENGTH {
        return Err(invalid("invalid_name"));
    }
    Ok(name.to_string())
}

fn clean_description(description: &str) -> Result<String, Refusal> {
    let description = description.trim();
    if description.chars().count() > MAX_DESCRIPTION_LENGTH {
        return Err(invalid("invalid_description"));
    }
    Ok(description.to_string())
}

fn stored_template(template: &mut Value) -> Result<String, Refusal> {
    model::stored_template(template).map_err(Refusal::Invalid)
}

fn stored_sheet(data: &mut Value, name: &str) -> Result<String, Refusal> {
    rules::normalize_sheet(data).map_err(Refusal::Invalid)?;
    put(data, "Name", json!(name));
    let raw = data.to_string();
    if raw.len() > MAX_DOCUMENT_SIZE {
        return Err(invalid("sheet_too_large"));
    }
    Ok(raw)
}

fn parse(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or(Value::Null)
}

fn campaign_view(campaign: &store::Campaign, role: Role) -> Value {
    json!({
        "id": campaign.id,
        "name": campaign.name,
        "description": campaign.description,
        "version": campaign.version,
        "rulesetVersion": campaign.ruleset_version,
        "createdAt": campaign.created_at,
        "updatedAt": campaign.updated_at,
        "role": role,
    })
}

/// Le modèle que suit la campagne. Seul celui qui l'a choisi reçoit de quoi l'ouvrir dans
/// son coffre.
fn model_view(campaign: &store::Campaign, actor: &str) -> Value {
    let Some(followed) = &campaign.followed else {
        return Value::Null;
    };
    let mine = followed.chosen_by == actor;
    let mut view = json!({
        "name": followed.name,
        "chosenBy": followed.chosen_by,
        "mine": mine,
    });
    if mine {
        put(&mut view, "documentId", json!(followed.document));
    }
    view
}

fn invite_view(invite: &store::Invite) -> Value {
    json!({
        "code": invite.code,
        "role": invite.role,
        "createdAt": invite.created_at,
        "expiresAt": invite.expires_at,
        "maxUses": invite.max_uses,
        "uses": invite.uses,
        "account": invite.account,
    })
}

fn flattened(template: &Value, sheet: &store::Sheet) -> (Value, rules::Flattened) {
    let data = parse(&sheet.data);
    let mut flat = rules::flatten(template, &data, sheet.xp);
    put(&mut flat.sheet, "Name", json!(sheet.name));
    (data, flat)
}

fn sheet_view(template: &Value, sheet: &store::Sheet, full: bool) -> Value {
    let (data, flat) = flattened(template, sheet);
    let mut view = json!({
        "id": sheet.id,
        "account": sheet.account,
        "name": sheet.name,
        "version": sheet.version,
        "xp": sheet.xp,
        "pendingXp": sheet.pending_xp,
        "createdAt": sheet.created_at,
        "updatedAt": sheet.updated_at,
        "computed": flat.computed,
    });
    if full {
        put(&mut view, "data", data);
        put(&mut view, "sheet", flat.sheet);
    }
    view
}

pub fn list(conn: &Connection, actor: &str) -> rusqlite::Result<Value> {
    let campaigns: Vec<Value> = store::memberships(conn, actor)?
        .iter()
        .map(|m| {
            let mut view = campaign_view(&m.campaign, m.role);
            put(&mut view, "members", json!(m.members));
            put(&mut view, "sheets", json!(m.sheets));
            view
        })
        .collect();
    Ok(json!(campaigns))
}

pub fn detail(conn: &Connection, actor: &str, campaign_id: &str) -> Outcome<Value> {
    let access = check!(enter(conn, actor, campaign_id, Action::View)?);
    let template = parse(&access.campaign.ruleset);
    let visible = if access.role.leads() {
        None
    } else {
        Some(actor)
    };

    let mut view = campaign_view(&access.campaign, access.role);
    let members = store::members(conn, campaign_id)?
        .iter()
        .map(|m| json!({ "account": m.account, "role": m.role, "joinedAt": m.joined_at }))
        .collect();
    put(&mut view, "members", members);
    let sheets = store::sheets(conn, campaign_id, visible)?
        .iter()
        .map(|s| sheet_view(&template, s, false))
        .collect();
    put(&mut view, "sheets", sheets);
    if access.role.leads() {
        let invites = store::invites(conn, campaign_id)?
            .iter()
            .filter(|i| allows(access.role, Action::Invite(i.role)))
            .map(invite_view)
            .collect();
        put(&mut view, "invites", invites);
    }
    put(&mut view, "template", model_view(&access.campaign, actor));
    put(&mut view, "ruleset", template);
    Ok(Ok(view))
}

/// `model` : modèle du coffre à suivre dès la création. Sans lui, `ruleset` est recopié tel quel.
pub fn create(
    conn: &Connection,
    actor: &str,
    name: &str,
    description: &str,
    ruleset: Option<Value>,
    model: Option<Follow>,
) -> Outcome<Value> {
    let name = check!(clean_name(name));
    let description = check!(clean_description(description));
    require!(
        store::count_owned(conn, actor)? < MAX_OWNED_CAMPAIGNS,
        invalid("too_many_campaigns")
    );
    let mut template = ruleset.unwrap_or_else(|| json!({ "Name": name }));
    let raw = check!(stored_template(&mut template));

    let tx = conn.unchecked_transaction()?;
    let id = store::insert_campaign(&tx, actor, &name, &description, &raw)?;
    if let Some(model) = model {
        check!(model::follow(&tx, &id, actor, &model)?.map_err(Refusal::Invalid));
    }
    tx.commit()?;
    detail(conn, actor, &id)
}

pub fn update(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    name: &str,
    description: &str,
    version: i64,
) -> Outcome<Value> {
    check!(enter(conn, actor, campaign_id, Action::EditCampaign)?);
    let name = check!(clean_name(name));
    let description = check!(clean_description(description));
    require!(
        store::update_campaign(conn, campaign_id, &name, &description, version)?,
        Refusal::Conflict("version_conflict")
    );
    detail(conn, actor, campaign_id)
}

pub fn archive(conn: &Connection, actor: &str, campaign_id: &str) -> Outcome<()> {
    check!(enter(conn, actor, campaign_id, Action::Archive)?);
    let tx = conn.unchecked_transaction()?;
    store::archive_campaign(&tx, campaign_id)?;
    tx.commit()?;
    Ok(Ok(()))
}

pub fn set_ruleset(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    mut ruleset: Value,
    version: i64,
) -> Outcome<Value> {
    let access = check!(enter(conn, actor, campaign_id, Action::EditRuleset)?);
    require!(
        access.campaign.followed.is_none(),
        Refusal::Conflict("template_followed")
    );
    let raw = check!(stored_template(&mut ruleset));
    require!(
        store::update_ruleset(conn, campaign_id, &raw, version)?,
        Refusal::Conflict("version_conflict")
    );
    detail(conn, actor, campaign_id)
}

/// `model` vient d'un coffre dont Connect a vérifié qu'il appartient à `actor`.
pub fn set_template(conn: &Connection, actor: &str, campaign_id: &str, model: &Follow) -> Outcome<Value> {
    check!(enter(conn, actor, campaign_id, Action::EditRuleset)?);
    check!(model::follow(conn, campaign_id, actor, model)?.map_err(Refusal::Invalid));
    detail(conn, actor, campaign_id)
}

pub fn unfollow_template(conn: &Connection, actor: &str, campaign_id: &str) -> Outcome<Value> {
    check!(enter(conn, actor, campaign_id, Action::EditRuleset)?);
    model::unfollow(conn, campaign_id)?;
    detail(conn, actor, campaign_id)
}

/// Les joueurs qui utilisent le modèle suivi, réservés à celui qui l'a choisi : ce sont les
/// abonnés à son code de partage. Les comptes du plugin sortent tels quels, Connect les
/// traduit en comptes Ashfall et ne les montre jamais au navigateur.
pub fn model_players(conn: &Connection, actor: &str, campaign_id: &str) -> Outcome<Value> {
    let access = check!(enter(conn, actor, campaign_id, Action::EditRuleset)?);
    let Some(followed) = access.campaign.followed.as_ref() else {
        return Ok(Err(Refusal::Forbidden));
    };
    require!(followed.chosen_by == actor, Refusal::Forbidden);
    let Some(code) = model::share_code(conn, followed)? else {
        return Ok(Ok(
            json!({ "model": followed.name, "shared": false, "players": [] }),
        ));
    };
    let players: Vec<Value> = model::players(conn, &code, &followed.account)?
        .iter()
        .map(|p| json!({ "meAccount": p.me_account, "sheets": p.sheets }))
        .collect();
    Ok(Ok(
        json!({ "model": followed.name, "shared": true, "players": players }),
    ))
}

pub fn create_invite(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    role: Role,
    max_uses: i64,
    hours: i64,
) -> Outcome<Value> {
    check!(enter(conn, actor, campaign_id, Action::Invite(role))?);
    require!(
        (1..=MAX_INVITE_USES).contains(&max_uses) && (1..=MAX_INVITE_HOURS).contains(&hours),
        invalid("invalid_invite")
    );
    let codes = store::invites(conn, campaign_id)?
        .iter()
        .filter(|i| i.account.is_none())
        .count();
    require!(codes < MAX_ACTIVE_INVITES, invalid("too_many_invites"));
    let invite = store::insert_invite(conn, campaign_id, role, actor, max_uses, hours * HOUR_MS, None)?;
    Ok(Ok(invite_view(&invite)))
}

/// Invitation à un seul compte, valable trente jours. Le redemander rend celle qui attend.
pub fn invite_player(conn: &Connection, actor: &str, campaign_id: &str, target: &str) -> Outcome<Value> {
    check!(enter(conn, actor, campaign_id, Action::Invite(Role::Player))?);
    require!(
        store::role_of(conn, campaign_id, target)?.is_none(),
        Refusal::Conflict("already_member")
    );
    let pending = store::invites(conn, campaign_id)?;
    if let Some(invite) = pending.iter().find(|i| i.account.as_deref() == Some(target)) {
        return Ok(Ok(invite_view(invite)));
    }
    let personal = pending.iter().filter(|i| i.account.is_some()).count();
    require!(personal < MAX_MEMBERS, invalid("too_many_invites"));
    let lifetime = MAX_INVITE_HOURS * HOUR_MS;
    let invite = store::insert_invite(conn, campaign_id, Role::Player, actor, 1, lifetime, Some(target))?;
    Ok(Ok(invite_view(&invite)))
}

/// Invitations qui attendent la réponse de ce compte.
pub fn invitations(conn: &Connection, actor: &str) -> rusqlite::Result<Value> {
    let invitations: Vec<Value> = store::invites_for(conn, actor)?
        .iter()
        .map(|(invite, campaign_name)| {
            json!({
                "code": invite.code,
                "campaign": { "id": invite.campaign_id, "name": campaign_name },
                "role": invite.role,
                "invitedBy": invite.created_by,
                "createdAt": invite.created_at,
                "expiresAt": invite.expires_at,
            })
        })
        .collect();
    Ok(json!({ "invitations": invitations }))
}

fn clean_code(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn decline(conn: &Connection, actor: &str, code: &str) -> Outcome<()> {
    require!(
        store::delete_invite_for(conn, &clean_code(code), actor)?,
        Refusal::NotFound
    );
    Ok(Ok(()))
}

pub fn revoke_invite(conn: &Connection, actor: &str, campaign_id: &str, code: &str) -> Outcome<()> {
    let access = check!(enter(
        conn,
        actor,
        campaign_id,
        Action::Invite(Role::Player)
    )?);
    let Some(invite) = store::invites(conn, campaign_id)?
        .into_iter()
        .find(|i| i.code == code)
    else {
        return Ok(Err(Refusal::NotFound));
    };
    require!(
        allows(access.role, Action::Invite(invite.role)),
        Refusal::Forbidden
    );
    store::delete_invite(conn, campaign_id, code)?;
    Ok(Ok(()))
}

/// Rejoindre deux fois avec le même code ne consomme qu'une place : un membre retrouve
/// simplement sa campagne.
pub fn join(conn: &Connection, actor: &str, code: &str) -> Outcome<Value> {
    let code = clean_code(code);
    let Some(invite) = store::invite(conn, &code)? else {
        return Ok(Err(Refusal::NotFound));
    };
    require!(
        invite.account.as_deref().is_none_or(|target| target == actor),
        Refusal::NotFound
    );
    let campaign_id = invite.campaign_id;
    require!(
        store::campaign(conn, &campaign_id)?.is_some(),
        Refusal::NotFound
    );

    if store::role_of(conn, &campaign_id, actor)?.is_none() {
        require!(invite.uses < invite.max_uses, Refusal::NotFound);
        require!(
            store::members(conn, &campaign_id)?.len() < MAX_MEMBERS,
            invalid("campaign_full")
        );
        let tx = conn.unchecked_transaction()?;
        require!(store::use_invite(&tx, &code)?, Refusal::NotFound);
        store::add_member(&tx, &campaign_id, actor, invite.role)?;
        tx.commit()?;
    }
    detail(conn, actor, &campaign_id)
}

fn keeps_an_owner(conn: &Connection, campaign_id: &str, current: Role) -> rusqlite::Result<bool> {
    Ok(current != Role::Owner || store::count_owners(conn, campaign_id)? > 1)
}

pub fn set_role(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    target: &str,
    role: Role,
) -> Outcome<Value> {
    check!(enter(conn, actor, campaign_id, Action::SetRole)?);
    let Some(current) = store::role_of(conn, campaign_id, target)? else {
        return Ok(Err(Refusal::NotFound));
    };
    require!(
        role == Role::Owner || keeps_an_owner(conn, campaign_id, current)?,
        Refusal::Conflict("last_owner")
    );
    let tx = conn.unchecked_transaction()?;
    store::set_role(&tx, campaign_id, target, role)?;
    if !role.leads() {
        model::unfollow_if_chosen_by(&tx, campaign_id, target)?;
    }
    tx.commit()?;
    detail(conn, actor, campaign_id)
}

/// Retirer un membre ne touche pas à ses fiches : les MJ les voient toujours, et il les
/// retrouve s'il revient.
pub fn remove_member(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    target: &str,
) -> Outcome<()> {
    let own = actor == target;
    check!(enter(
        conn,
        actor,
        campaign_id,
        Action::RemoveMember { own }
    )?);
    let Some(current) = store::role_of(conn, campaign_id, target)? else {
        return Ok(Err(Refusal::NotFound));
    };
    require!(
        keeps_an_owner(conn, campaign_id, current)?,
        Refusal::Conflict("last_owner")
    );
    let tx = conn.unchecked_transaction()?;
    store::remove_member(&tx, campaign_id, target)?;
    model::unfollow_if_chosen_by(&tx, campaign_id, target)?;
    tx.commit()?;
    Ok(Ok(()))
}

/// Comparé ici plutôt qu'en SQL : NOCASE de SQLite ignore les lettres accentuées.
fn name_taken(
    conn: &Connection,
    campaign_id: &str,
    account: &str,
    name: &str,
    except: &str,
) -> rusqlite::Result<bool> {
    let wanted = name.to_lowercase();
    Ok(store::sheets(conn, campaign_id, Some(account))?
        .iter()
        .any(|s| s.id != except && s.name.to_lowercase() == wanted))
}

pub fn sheet(conn: &Connection, actor: &str, campaign_id: &str, sheet_id: &str) -> Outcome<Value> {
    let read = |own| Action::ReadSheet { own };
    let (access, sheet) = check!(enter_sheet(conn, actor, campaign_id, sheet_id, read)?);
    Ok(Ok(sheet_view(
        &parse(&access.campaign.ruleset),
        &sheet,
        true,
    )))
}

pub fn create_sheet(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    name: &str,
    data: Value,
) -> Outcome<Value> {
    new_sheet(conn, actor, campaign_id, name, data, false)
}

/// Fiche reprise du coffre. Apportée par un MJ, son expérience est inscrite au registre ;
/// celle d'un joueur, qu'il règle lui-même dans son coffre, est seulement gardée pour que le
/// MJ la retrouve dans le registre et décide de l'inscrire.
pub fn import_sheet(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    name: &str,
    data: Value,
) -> Outcome<Value> {
    new_sheet(conn, actor, campaign_id, name, data, true)
}

/// Une fiche neuve peut dépasser ses points : c'est le cas d'une fiche reprise du coffre dont
/// l'expérience n'est pas encore inscrite. Le dépassement est signalé, pas refusé.
fn new_sheet(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    name: &str,
    mut data: Value,
    from_vault: bool,
) -> Outcome<Value> {
    let access = check!(enter(conn, actor, campaign_id, Action::CreateSheet)?);
    let name = check!(clean_name(name));
    let vault_xp = match from_vault {
        true => rules::sheet_xp(&parse(&access.campaign.ruleset), &data).min(MAX_XP_DELTA),
        false => 0,
    };
    let raw = check!(stored_sheet(&mut data, &name));
    require!(
        store::sheets(conn, campaign_id, Some(actor))?.len() < MAX_SHEETS_PER_MEMBER,
        invalid("too_many_sheets")
    );
    require!(
        !name_taken(conn, campaign_id, actor, &name, "")?,
        Refusal::Conflict("name_already_used")
    );
    let tx = conn.unchecked_transaction()?;
    let id = store::insert_sheet(&tx, campaign_id, actor, &name, &raw, vault_xp)?;
    if vault_xp > 0 && access.role.leads() {
        if let Some(created) = store::sheet(&tx, campaign_id, &id)? {
            store::add_xp(&tx, &created, vault_xp, VAULT_XP_REASON, actor, VAULT_XP_KEY)?;
        }
    }
    tx.commit()?;
    sheet(conn, actor, campaign_id, &id)
}

pub fn update_sheet(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    sheet_id: &str,
    name: &str,
    mut data: Value,
    version: i64,
) -> Outcome<Value> {
    let write = |own| Action::WriteSheet { own };
    let (access, current) = check!(enter_sheet(conn, actor, campaign_id, sheet_id, write)?);
    let name = check!(clean_name(name));
    let raw = check!(stored_sheet(&mut data, &name));

    if !access.role.leads() {
        let template = parse(&access.campaign.ruleset);
        let before = rules::flatten(&template, &parse(&current.data), current.xp).computed;
        let after = rules::flatten(&template, &data, current.xp).computed;
        if let (Some(before), Some(after)) = (before, after) {
            require!(!after.worsens(&before), invalid("over_budget"));
        }
    }
    require!(
        !name_taken(conn, campaign_id, &current.account, &name, sheet_id)?,
        Refusal::Conflict("name_already_used")
    );
    require!(
        store::update_sheet(conn, sheet_id, &name, &raw, version)?,
        Refusal::Conflict("version_conflict")
    );
    sheet(conn, actor, campaign_id, sheet_id)
}

pub fn delete_sheet(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    sheet_id: &str,
) -> Outcome<()> {
    let delete = |own| Action::DeleteSheet { own };
    check!(enter_sheet(conn, actor, campaign_id, sheet_id, delete)?);
    store::delete_sheet(conn, sheet_id)?;
    Ok(Ok(()))
}

/// `request_key` identifie la demande : rejouée (double clic, nouvel essai après une coupure),
/// elle ne donne pas l'expérience une seconde fois.
pub fn grant_xp(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    sheet_id: &str,
    delta: i64,
    reason: &str,
    request_key: &str,
) -> Outcome<Value> {
    let (_, sheet) = check!(enter_sheet(conn, actor, campaign_id, sheet_id, |_| {
        Action::GrantXp
    })?);
    let reason = reason.trim();
    let request_key = request_key.trim();
    require!(
        delta != 0
            && delta.abs() <= MAX_XP_DELTA
            && sheet.xp + delta <= MAX_XP_TOTAL
            && reason.chars().count() <= MAX_REASON_LENGTH
            && !request_key.is_empty()
            && request_key.len() <= MAX_REQUEST_KEY_LENGTH,
        invalid("invalid_grant")
    );

    let tx = conn.unchecked_transaction()?;
    let (xp, duplicate) = match store::add_xp(&tx, &sheet, delta, reason, actor, request_key)? {
        XpWrite::Added(total) => (total, false),
        XpWrite::Duplicate(total) => (total, true),
        XpWrite::BelowZero => return Ok(Err(invalid("xp_below_zero"))),
    };
    tx.commit()?;
    Ok(Ok(json!({ "xp": xp, "duplicate": duplicate })))
}

pub fn xp_log(conn: &Connection, actor: &str, campaign_id: &str, sheet_id: &str) -> Outcome<Value> {
    let read = |own| Action::ReadSheet { own };
    let (_, sheet) = check!(enter_sheet(conn, actor, campaign_id, sheet_id, read)?);
    let entries: Vec<Value> = store::xp_entries(conn, sheet_id, XP_LOG_LIMIT)?
        .iter()
        .map(|e| {
            json!({
                "id": e.id,
                "delta": e.delta,
                "reason": e.reason,
                "grantedBy": e.granted_by,
                "createdAt": e.created_at,
            })
        })
        .collect();
    Ok(Ok(json!({ "xp": sheet.xp, "pendingXp": sheet.pending_xp, "entries": entries })))
}

pub struct Preview {
    pub data: Value,
    /// Modèle en cours de modification, réservé à qui peut l'enregistrer.
    pub ruleset: Option<Value>,
    /// Fiche existante dont on reprend l'expérience.
    pub sheet_id: Option<String>,
    /// Expérience à simuler, réservée aux MJ.
    pub xp: Option<i64>,
}

/// Calcule une fiche sans rien écrire : c'est ce que le portail affiche pendant la saisie.
pub fn preview(
    conn: &Connection,
    actor: &str,
    campaign_id: &str,
    input: Preview,
) -> Outcome<Value> {
    let access = check!(enter(conn, actor, campaign_id, Action::View)?);
    let template = match input.ruleset {
        Some(mut draft) => {
            require!(allows(access.role, Action::EditRuleset), Refusal::Forbidden);
            check!(stored_template(&mut draft));
            draft
        }
        None => parse(&access.campaign.ruleset),
    };
    let mut data = input.data;
    check!(rules::normalize_sheet(&mut data).map_err(Refusal::Invalid));

    let read = |own| Action::ReadSheet { own };
    let stored_xp = match input.sheet_id.as_deref() {
        Some(id) => {
            check!(enter_sheet(conn, actor, campaign_id, id, read)?)
                .1
                .xp
        }
        None => 0,
    };
    let xp = match input.xp {
        Some(xp) if access.role.leads() => xp.clamp(0, MAX_XP_TOTAL),
        _ => stored_xp,
    };
    let flat = rules::flatten(&template, &data, xp);
    Ok(Ok(
        json!({ "sheet": flat.sheet, "computed": flat.computed }),
    ))
}

/// Ce que le plugin d'un joueur reçoit : ses campagnes, leur modèle et ses propres fiches,
/// déjà calculées, au format qu'il sait lire.
pub fn for_plugin(conn: &Connection, account: &str) -> rusqlite::Result<Value> {
    let mut campaigns = Vec::new();
    for mut membership in store::memberships(conn, account)? {
        model::refresh(conn, &mut membership.campaign)?;
        let campaign = &membership.campaign;
        let template = parse(&campaign.ruleset);
        let sheets: Vec<Value> = store::sheets(conn, &campaign.id, Some(account))?
            .iter()
            .map(|sheet| {
                json!({
                    "id": sheet.id,
                    "version": sheet.version,
                    "xp": sheet.xp,
                    "updatedAt": sheet.updated_at,
                    "sheet": flattened(&template, sheet).1.sheet,
                })
            })
            .collect();
        campaigns.push(json!({
            "id": campaign.id,
            "name": campaign.name,
            "role": membership.role,
            "templateVersion": campaign.ruleset_version,
            "template": template,
            "sheets": sheets,
        }));
    }
    Ok(json!({ "campaigns": campaigns }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    const KEDA: &str = "11111111-1111-1111-1111-111111111111";
    const ROGER: &str = "22222222-2222-2222-2222-222222222222";
    const IESHA: &str = "33333333-3333-3333-3333-333333333333";
    const VEEN: &str = "44444444-4444-4444-4444-444444444444";

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init_db(&conn).unwrap();
        crate::accounts::init_schema(&conn).unwrap();
        store::init_schema(&conn).unwrap();
        store::init_schema(&conn).unwrap();
        conn
    }

    const KEDA_VAULT: &str = "ME-KEDA0001";
    const ROGER_VAULT: &str = "ME-ROGER001";
    const IESHA_VAULT: &str = "ME-IESHA001";
    const VEEN_VAULT: &str = "ME-VEEN0001";

    /// Coffre du plugin. Son jeton est réduit à un octet répété.
    fn vault(conn: &Connection, account: &str, token: u8) {
        conn.execute(
            "INSERT INTO me_account (id, token_hash, created_at, last_seen_at) VALUES (?1, ?2, 0, 0)",
            params![account, vec![token; 32]],
        )
        .unwrap();
    }

    fn document(conn: &Connection, account: &str, doc: (&str, &str, &str), data: &Value, version: i64) {
        let (id, kind, name) = doc;
        conn.execute(
            "INSERT OR REPLACE INTO me_document (id, account_id, kind, name, data, version, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
            params![id, account, kind, name, data.to_string(), version],
        )
        .unwrap();
    }

    /// Lys d'Or tel que le porte le coffre de son auteur, publié sous le code 7Y86DH.
    fn authored(attribute_points: i64) -> Value {
        let mut template = ruleset();
        put(&mut template, "IsSubscription", json!(false));
        if let Some(ashfall) = template.get_mut("Ashfall") {
            put(ashfall, "AttributePoints", json!(attribute_points));
        }
        template
    }

    fn follow_doc(account: &str, document: &str) -> Follow {
        Follow {
            account: account.to_string(),
            document: document.to_string(),
        }
    }

    fn ruleset_of(conn: &Connection, actor: &str, campaign: &str) -> Value {
        ok(detail(conn, actor, campaign))["ruleset"].clone()
    }

    fn ruleset() -> Value {
        json!({
            "Name": "Lys d'Or",
            "IsSubscription": true,
            "SourceCode": "7Y86DH",
            "CounterDefinitions": [{ "Id": "k0000001", "Name": "Expérience", "DefaultMax": 100 }],
            "Ashfall": {
                "Attributes": [
                    { "Id": "a0000001", "Name": "Dextérité", "Abbr": "DEX", "Default": 0 },
                    { "Id": "a0000002", "Name": "Vitalité", "Abbr": "VIT", "Default": 0 },
                ],
                "AttributePoints": 4,
                "Hp": { "AttributeId": "a0000002", "Cap": 2 },
                "Combat": [{ "Id": "c0000001", "Name": "Attaque", "Abbr": "ATT", "Base": "class", "Cap": 2 }],
                "Skills": [{ "Id": "s0000001", "Name": "Discrétion", "AttributeId": "a0000001" }],
                "SkillPoints": 3,
                "SkillCap": 2,
                "Roles": [{ "Id": "r0000001", "Name": "Combattant", "BaseHp": 7 }],
                "Classes": [{ "Id": "l0000001", "Name": "Ninja", "RoleId": "r0000001", "AttackAttributeId": "a0000001" }],
                "Ranks": [
                    { "Id": "g0000001", "Name": "Recrue", "Xp": 0, "Abilities": 0 },
                    { "Id": "g0000002", "Name": "Novice", "Xp": 10, "Abilities": 1 },
                ],
                "Milestones": [{ "Id": "p0000001", "Xp": 10, "AttributePoints": 2, "SkillPoints": 1 }],
                "XpCounterId": "k0000001",
            },
        })
    }

    fn choices(dexterity: i64, vitality: i64) -> Value {
        json!({
            "Hp": 100,
            "HpMax": 100,
            "Ashfall": {
                "ClassId": "l0000001",
                "Attributes": { "a0000001": dexterity, "a0000002": vitality },
                "Skills": { "s0000001": 2 },
            },
        })
    }

    fn ok<T>(outcome: Outcome<T>) -> T {
        outcome.unwrap().unwrap()
    }

    fn refused<T: std::fmt::Debug>(outcome: Outcome<T>) -> Refusal {
        outcome.unwrap().unwrap_err()
    }

    fn id(view: &Value) -> String {
        view["id"].as_str().unwrap().to_string()
    }

    /// Campagne de Keda, avec Roger en MJ et Iesha en joueuse.
    fn eloise(conn: &Connection, campaign: &str) -> String {
        id(&ok(create_sheet(conn, IESHA, campaign, "Éloïse", choices(3, 1))))
    }

    fn edit_as_owner(
        conn: &Connection,
        campaign: &str,
        sheet_id: &str,
        data: Value,
        version: i64,
    ) -> Outcome<Value> {
        update_sheet(conn, IESHA, campaign, sheet_id, "Éloïse", data, version)
    }

    fn table(conn: &Connection) -> String {
        let campaign = id(&ok(create(conn, KEDA, "Lys d'Or", "", Some(ruleset()), None)));
        for (account, role) in [(ROGER, Role::Gm), (IESHA, Role::Player)] {
            let invite = ok(create_invite(conn, KEDA, &campaign, role, 1, 24));
            ok(join(conn, account, invite["code"].as_str().unwrap()));
        }
        campaign
    }

    #[test]
    fn creation_et_cloisonnement() {
        let conn = db();
        let created = ok(create(
            &conn,
            KEDA,
            "  Lys d'Or ",
            " Compagnie ",
            Some(ruleset()),
            None,
        ));
        let campaign = id(&created);
        assert_eq!(created["name"], "Lys d'Or");
        assert_eq!(created["description"], "Compagnie");
        assert_eq!(created["role"], "owner");
        assert_eq!(created["members"][0]["account"], KEDA);
        assert!(created["ruleset"].get("IsSubscription").is_none());
        assert!(created["ruleset"].get("SourceCode").is_none());
        assert_eq!(
            created["ruleset"]["StatDefinitions"]
                .as_array()
                .unwrap()
                .len(),
            4
        );

        assert_eq!(list(&conn, KEDA).unwrap().as_array().unwrap().len(), 1);
        assert_eq!(list(&conn, ROGER).unwrap(), json!([]));
        assert_eq!(refused(detail(&conn, ROGER, &campaign)), Refusal::NotFound);
        assert_eq!(refused(detail(&conn, KEDA, "inconnue")), Refusal::NotFound);

        let bare = ok(create(&conn, KEDA, "Sans modèle", "", None, None));
        assert_eq!(bare["ruleset"]["Name"], "Sans modèle");
        assert_eq!(
            refused(create(&conn, KEDA, " ", "", None, None)),
            invalid("invalid_name")
        );
        for n in 0..3 {
            ok(create(&conn, KEDA, &format!("Campagne {n}"), "", None, None));
        }
        assert_eq!(
            refused(create(&conn, KEDA, "De trop", "", None, None)),
            invalid("too_many_campaigns")
        );
        ok(create(&conn, ROGER, "Celle de Roger", "", None, None));
    }

    #[test]
    fn invitations() {
        let conn = db();
        let campaign = table(&conn);
        let seen = ok(detail(&conn, KEDA, &campaign));
        assert_eq!(seen["members"].as_array().unwrap().len(), 3);
        assert_eq!(seen["invites"], json!([]));

        assert_eq!(
            refused(create_invite(&conn, ROGER, &campaign, Role::Gm, 1, 24)),
            Refusal::Forbidden
        );
        assert_eq!(
            refused(create_invite(&conn, KEDA, &campaign, Role::Owner, 1, 24)),
            Refusal::Forbidden
        );
        assert_eq!(
            refused(create_invite(&conn, IESHA, &campaign, Role::Player, 1, 24)),
            Refusal::Forbidden
        );
        assert_eq!(
            refused(create_invite(&conn, KEDA, &campaign, Role::Player, 0, 24)),
            invalid("invalid_invite")
        );

        let for_gm = ok(create_invite(&conn, KEDA, &campaign, Role::Gm, 5, 24));
        let for_players = ok(create_invite(&conn, ROGER, &campaign, Role::Player, 1, 24));
        let code = for_players["code"].as_str().unwrap();
        assert_eq!(
            ok(detail(&conn, KEDA, &campaign))["invites"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            ok(detail(&conn, ROGER, &campaign))["invites"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(ok(detail(&conn, IESHA, &campaign)).get("invites").is_none());
        assert_eq!(
            refused(revoke_invite(
                &conn,
                ROGER,
                &campaign,
                for_gm["code"].as_str().unwrap()
            )),
            Refusal::Forbidden
        );

        ok(join(&conn, IESHA, code));
        let spaced = format!("{}-{}", code[..4].to_lowercase(), &code[4..]);
        assert_eq!(ok(join(&conn, VEEN, &spaced))["role"], "player");
        ok(join(&conn, VEEN, code));
        let other = "55555555-5555-5555-5555-555555555555";
        assert_eq!(refused(join(&conn, other, code)), Refusal::NotFound);
        assert_eq!(refused(join(&conn, other, "ZZZZZZZZ")), Refusal::NotFound);

        ok(revoke_invite(
            &conn,
            KEDA,
            &campaign,
            for_gm["code"].as_str().unwrap(),
        ));
        assert_eq!(
            refused(join(&conn, other, for_gm["code"].as_str().unwrap())),
            Refusal::NotFound
        );
    }

    #[test]
    fn invitation_expiree() {
        let conn = db();
        let campaign = table(&conn);
        let invite = ok(create_invite(&conn, KEDA, &campaign, Role::Player, 5, 1));
        conn.execute("UPDATE campaign_invite SET expires_at = 1", [])
            .unwrap();
        assert_eq!(
            refused(join(&conn, VEEN, invite["code"].as_str().unwrap())),
            Refusal::NotFound
        );
        assert_eq!(ok(detail(&conn, KEDA, &campaign))["invites"], json!([]));
    }

    #[test]
    fn roles_et_dernier_proprietaire() {
        let conn = db();
        let campaign = table(&conn);
        assert_eq!(
            refused(set_role(&conn, ROGER, &campaign, IESHA, Role::Gm)),
            Refusal::Forbidden
        );
        assert_eq!(
            refused(set_role(&conn, KEDA, &campaign, VEEN, Role::Gm)),
            Refusal::NotFound
        );
        assert_eq!(
            refused(set_role(&conn, KEDA, &campaign, KEDA, Role::Gm)),
            Refusal::Conflict("last_owner")
        );
        assert_eq!(
            refused(remove_member(&conn, KEDA, &campaign, KEDA)),
            Refusal::Conflict("last_owner")
        );
        assert_eq!(
            refused(remove_member(&conn, ROGER, &campaign, IESHA)),
            Refusal::Forbidden
        );

        ok(set_role(&conn, KEDA, &campaign, ROGER, Role::Owner));
        assert_eq!(
            ok(set_role(&conn, KEDA, &campaign, KEDA, Role::Player))["role"],
            "player"
        );
        ok(remove_member(&conn, KEDA, &campaign, KEDA));
        assert_eq!(refused(detail(&conn, KEDA, &campaign)), Refusal::NotFound);
        ok(remove_member(&conn, ROGER, &campaign, IESHA));
        assert_eq!(
            ok(detail(&conn, ROGER, &campaign))["members"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn fiches_visibles_selon_le_role() {
        let conn = db();
        let campaign = table(&conn);
        let created = ok(create_sheet(
            &conn,
            IESHA,
            &campaign,
            "Éloïse",
            choices(3, 1),
        ));
        let sheet_id = id(&created);
        assert_eq!(created["account"], IESHA);
        assert_eq!(created["sheet"]["Name"], "Éloïse");
        assert_eq!(created["sheet"]["HpMax"], 8);
        assert_eq!(created["sheet"]["TemplateName"], "Lys d'Or");
        assert_eq!(created["computed"]["rank"]["name"], "Recrue");
        assert_eq!(created["computed"]["overBudget"], false);
        ok(create_sheet(&conn, KEDA, &campaign, "PNJ", json!({})));

        assert_eq!(
            ok(detail(&conn, IESHA, &campaign))["sheets"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            ok(detail(&conn, ROGER, &campaign))["sheets"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            ok(sheet(&conn, ROGER, &campaign, &sheet_id))["name"],
            "Éloïse"
        );

        let invite = ok(create_invite(&conn, KEDA, &campaign, Role::Player, 1, 24));
        ok(join(&conn, VEEN, invite["code"].as_str().unwrap()));
        assert_eq!(
            refused(sheet(&conn, VEEN, &campaign, &sheet_id)),
            Refusal::NotFound
        );
        assert_eq!(
            refused(update_sheet(
                &conn,
                VEEN,
                &campaign,
                &sheet_id,
                "Volée",
                choices(0, 0),
                1
            )),
            Refusal::NotFound
        );
        assert_eq!(
            refused(delete_sheet(&conn, VEEN, &campaign, &sheet_id)),
            Refusal::NotFound
        );
        assert_eq!(
            refused(xp_log(&conn, VEEN, &campaign, &sheet_id)),
            Refusal::NotFound
        );

        assert_eq!(
            refused(create_sheet(&conn, IESHA, &campaign, "éloïse", json!({}))),
            Refusal::Conflict("name_already_used")
        );
        ok(create_sheet(&conn, VEEN, &campaign, "Éloïse", json!({})));

        ok(delete_sheet(&conn, ROGER, &campaign, &sheet_id));
        assert_eq!(
            refused(sheet(&conn, IESHA, &campaign, &sheet_id)),
            Refusal::NotFound
        );
        ok(create_sheet(&conn, IESHA, &campaign, "Éloïse", json!({})));
    }

    #[test]
    fn ecritures_concurrentes_et_budget() {
        let conn = db();
        let campaign = table(&conn);
        let sheet_id = eloise(&conn, &campaign);
        let edit = |actor: &str, data: Value, version: i64| {
            update_sheet(&conn, actor, &campaign, &sheet_id, "Éloïse", data, version)
        };

        assert_eq!(refused(edit(IESHA, choices(4, 1), 1)), invalid("over_budget"));
        let saved = ok(edit(IESHA, choices(2, 2), 1));
        assert_eq!(saved["version"], 2);
        assert_eq!(saved["sheet"]["HpMax"], 9);
        assert_eq!(
            refused(edit(IESHA, choices(1, 1), 1)),
            Refusal::Conflict("version_conflict")
        );

        let forced = ok(edit(ROGER, choices(6, 2), 2));
        assert_eq!(forced["computed"]["overBudget"], true);
        let eased = ok(edit(IESHA, choices(5, 2), 3));
        assert_eq!(eased["computed"]["overBudget"], true);
        assert_eq!(refused(edit(IESHA, choices(5, 3), 4)), invalid("over_budget"));

        let mut negative = choices(1, 1);
        negative["Ashfall"]["Attributes"]["a0000001"] = json!(-2);
        assert_eq!(refused(edit(IESHA, negative, 4)), invalid("invalid_allocation"));
    }

    #[test]
    fn experience_en_registre() {
        let conn = db();
        let campaign = table(&conn);
        let sheet_id = eloise(&conn, &campaign);
        let grant = |actor: &str, delta: i64, reason: &str, key: &str| {
            grant_xp(&conn, actor, &campaign, &sheet_id, delta, reason, key)
        };

        assert_eq!(refused(grant(IESHA, 50, "", "k1")), Refusal::Forbidden);
        assert_eq!(refused(grant(ROGER, 0, "", "k1")), invalid("invalid_grant"));
        assert_eq!(refused(grant(ROGER, 5, "", " ")), invalid("invalid_grant"));
        assert_eq!(refused(grant(ROGER, -1, "", "k0")), invalid("xp_below_zero"));

        let granted = ok(grant(ROGER, 12, " Siège de Dalamud ", "k1"));
        assert_eq!(granted, json!({ "xp": 12, "duplicate": false }));
        let replayed = ok(grant(ROGER, 12, "Siège de Dalamud", "k1"));
        assert_eq!(replayed, json!({ "xp": 12, "duplicate": true }));
        assert_eq!(ok(grant(KEDA, -2, "Correction", "k2"))["xp"], 10);

        let log = ok(xp_log(&conn, IESHA, &campaign, &sheet_id));
        assert_eq!(log["xp"], 10);
        let entries = log["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["delta"], -2);
        assert_eq!(entries[0]["grantedBy"], KEDA);
        assert_eq!(entries[1]["reason"], "Siège de Dalamud");

        let seen = ok(sheet(&conn, IESHA, &campaign, &sheet_id));
        assert_eq!(seen["version"], 1);
        assert_eq!(seen["computed"]["rank"]["name"], "Novice");
        assert_eq!(
            seen["computed"]["attributePoints"],
            json!({ "available": 6, "used": 4 })
        );
        assert_eq!(seen["sheet"]["Counters"][0]["Value"], 10);
        ok(edit_as_owner(&conn, &campaign, &sheet_id, choices(4, 2), 1));
    }

    #[test]
    fn modele_modifie_et_fiches_qui_suivent() {
        let conn = db();
        let campaign = table(&conn);
        let sheet_id = id(&ok(create_sheet(
            &conn,
            IESHA,
            &campaign,
            "Éloïse",
            choices(3, 1),
        )));

        assert_eq!(
            refused(set_ruleset(&conn, IESHA, &campaign, ruleset(), 1)),
            Refusal::Forbidden
        );
        let mut changed = ruleset();
        changed["Ashfall"]["Skills"] = json!([]);
        changed["Ashfall"]["Roles"][0]["BaseHp"] = json!(10);
        let saved = ok(set_ruleset(&conn, ROGER, &campaign, changed.clone(), 1));
        assert_eq!(saved["rulesetVersion"], 2);
        assert_eq!(
            refused(set_ruleset(&conn, KEDA, &campaign, changed.clone(), 1)),
            Refusal::Conflict("version_conflict")
        );
        changed["Ashfall"]["Ranks"] = json!([]);
        assert_eq!(
            refused(set_ruleset(&conn, KEDA, &campaign, changed, 2)),
            invalid("missing_rank")
        );

        let seen = ok(sheet(&conn, IESHA, &campaign, &sheet_id));
        assert_eq!(seen["sheet"]["HpMax"], 11);
        assert_eq!(seen["computed"]["orphans"], json!(["s0000001"]));
        assert_eq!(seen["data"]["Ashfall"]["Skills"]["s0000001"], 2);
        assert_eq!(seen["version"], 1);
    }

    #[test]
    fn reprise_du_coffre_et_experience() {
        let conn = db();
        let campaign = table(&conn);
        let vault = |xp: i64, counter: &str, name: &str| {
            let mut data = choices(3, 1);
            data["Counters"] = json!([{ "Id": counter, "Name": name, "Value": xp, "Max": 120 }]);
            data
        };
        let log = |actor, sheet_id: &str| ok(xp_log(&conn, actor, &campaign, sheet_id));

        let import = |actor, name, data| id(&ok(import_sheet(&conn, actor, &campaign, name, data)));

        let garde = import(ROGER, "Garde", vault(65, "k0000001", "Expérience"));
        assert_eq!(log(ROGER, &garde)["xp"], 65);
        assert_eq!(log(ROGER, &garde)["entries"][0]["reason"], VAULT_XP_REASON);
        let seen = ok(sheet(&conn, ROGER, &campaign, &garde));
        assert_eq!(seen["computed"]["rank"]["name"], "Novice");

        let eloise = import(IESHA, "Éloïse", vault(30, "x0000009", "expérience"));
        assert_eq!(log(ROGER, &eloise)["xp"], 0);
        assert_eq!(log(ROGER, &eloise)["pendingXp"], 30);
        assert_eq!(log(ROGER, &eloise)["entries"], json!([]));
        assert_eq!(log(ROGER, &garde)["pendingXp"], 0);
        let listed = ok(detail(&conn, ROGER, &campaign));
        let pending = |name: &str| {
            let sheets = listed["sheets"].as_array().unwrap();
            sheets.iter().find(|s| s["name"] == name).unwrap()["pendingXp"].clone()
        };
        assert_eq!(pending("Éloïse"), 30);
        assert_eq!(pending("Garde"), 0);
        ok(grant_xp(&conn, ROGER, &campaign, &eloise, 25, "", "k1"));
        assert_eq!(log(IESHA, &eloise)["pendingXp"], 0);

        let ether = import(IESHA, "Autre", vault(50, "k0000001", "Éther"));
        assert_eq!(log(IESHA, &ether)["pendingXp"], 0);
        let data = vault(40, "k0000001", "Expérience");
        let neuve = id(&ok(create_sheet(&conn, KEDA, &campaign, "PNJ", data)));
        assert_eq!(log(KEDA, &neuve)["xp"], 0);
        assert_eq!(log(KEDA, &neuve)["pendingXp"], 0);
    }

    #[test]
    fn apercu_sans_ecriture() {
        let conn = db();
        let campaign = table(&conn);
        let sheet_id = id(&ok(create_sheet(
            &conn,
            IESHA,
            &campaign,
            "Éloïse",
            choices(3, 1),
        )));
        ok(grant_xp(&conn, ROGER, &campaign, &sheet_id, 10, "", "k1"));
        let input = |ruleset, sheet_id: Option<&str>, xp| Preview {
            data: choices(4, 2),
            ruleset,
            sheet_id: sheet_id.map(str::to_string),
            xp,
        };

        let fresh = ok(preview(
            &conn,
            IESHA,
            &campaign,
            input(None, None, Some(500)),
        ));
        assert_eq!(fresh["computed"]["xp"], 0);
        assert_eq!(fresh["computed"]["overBudget"], true);
        let own = ok(preview(
            &conn,
            IESHA,
            &campaign,
            input(None, Some(&sheet_id), None),
        ));
        assert_eq!(own["computed"]["xp"], 10);
        assert_eq!(own["computed"]["overBudget"], false);
        assert_eq!(own["sheet"]["HpMax"], 9);

        assert_eq!(
            refused(preview(
                &conn,
                IESHA,
                &campaign,
                input(Some(ruleset()), None, None)
            )),
            Refusal::Forbidden
        );
        let mut draft = ruleset();
        draft["Ashfall"]["Roles"][0]["BaseHp"] = json!(20);
        let drafted = ok(preview(
            &conn,
            ROGER,
            &campaign,
            input(Some(draft), None, Some(10)),
        ));
        assert_eq!(drafted["sheet"]["HpMax"], 22);
        assert_eq!(drafted["computed"]["rank"]["name"], "Novice");

        assert_eq!(ok(sheet(&conn, IESHA, &campaign, &sheet_id))["version"], 1);
        assert_eq!(ok(detail(&conn, KEDA, &campaign))["rulesetVersion"], 1);
    }

    #[test]
    fn vue_du_plugin_et_archivage() {
        let conn = db();
        let campaign = table(&conn);
        let sheet_id = id(&ok(create_sheet(
            &conn,
            IESHA,
            &campaign,
            "Éloïse",
            choices(3, 1),
        )));
        ok(create_sheet(&conn, ROGER, &campaign, "Garde", json!({})));
        ok(grant_xp(&conn, ROGER, &campaign, &sheet_id, 10, "", "k1"));

        let view = for_plugin(&conn, IESHA).unwrap();
        let campaigns = view["campaigns"].as_array().unwrap();
        assert_eq!(campaigns.len(), 1);
        assert_eq!(campaigns[0]["role"], "player");
        assert_eq!(campaigns[0]["template"]["Name"], "Lys d'Or");
        let sheets = campaigns[0]["sheets"].as_array().unwrap();
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0]["sheet"]["Name"], "Éloïse");
        assert_eq!(
            sheets[0]["sheet"]["Stats"][0],
            json!({ "Id": "c0000001", "Name": "Attaque", "Modifier": 3 })
        );
        assert_eq!(sheets[0]["sheet"]["Counters"][0]["Value"], 10);
        assert_eq!(for_plugin(&conn, VEEN).unwrap(), json!({ "campaigns": [] }));

        assert_eq!(
            refused(archive(&conn, ROGER, &campaign)),
            Refusal::Forbidden
        );
        ok(archive(&conn, KEDA, &campaign));
        assert_eq!(refused(detail(&conn, KEDA, &campaign)), Refusal::NotFound);
        assert_eq!(list(&conn, IESHA).unwrap(), json!([]));
        assert_eq!(
            for_plugin(&conn, IESHA).unwrap(),
            json!({ "campaigns": [] })
        );
        ok(create(&conn, KEDA, "Lys d'Or", "", None, None));
    }

    #[test]
    fn nom_de_campagne_modifie() {
        let conn = db();
        let campaign = table(&conn);
        assert_eq!(
            refused(update(&conn, ROGER, &campaign, "Autre", "", 1)),
            Refusal::Forbidden
        );
        let renamed = ok(update(
            &conn,
            KEDA,
            &campaign,
            "Lys d'Or, saison 2",
            "Suite",
            1,
        ));
        assert_eq!(renamed["name"], "Lys d'Or, saison 2");
        assert_eq!(renamed["version"], 2);
        assert_eq!(
            refused(update(&conn, KEDA, &campaign, "Encore", "", 1)),
            Refusal::Conflict("version_conflict")
        );
        assert_eq!(
            refused(update(&conn, KEDA, &campaign, "x", &"y".repeat(2001), 2)),
            invalid("invalid_description")
        );
    }

    #[test]
    fn modele_suivi_en_direct() {
        let conn = db();
        vault(&conn, KEDA_VAULT, 1);
        document(&conn, KEDA_VAULT, ("t1", "template", "Lys d'Or"), &authored(4), 1);
        let created = ok(create(
            &conn,
            KEDA,
            "Acte III",
            "",
            None,
            Some(follow_doc(KEDA_VAULT, "t1")),
        ));
        let campaign = id(&created);
        assert_eq!(created["template"]["name"], "Lys d'Or");
        assert_eq!(created["template"]["mine"], true);
        assert_eq!(created["template"]["documentId"], "t1");
        assert_eq!(created["ruleset"]["Name"], "Lys d'Or");
        assert!(created["ruleset"].get("SourceCode").is_none());
        let version = created["rulesetVersion"].as_i64().unwrap();

        let invite = ok(create_invite(&conn, KEDA, &campaign, Role::Gm, 1, 24));
        ok(join(&conn, ROGER, invite["code"].as_str().unwrap()));
        let seen = ok(detail(&conn, ROGER, &campaign));
        assert_eq!(seen["template"]["mine"], false);
        assert!(seen["template"].get("documentId").is_none());

        document(&conn, KEDA_VAULT, ("t1", "template", "Lys d'Or"), &authored(6), 2);
        let seen = ok(detail(&conn, ROGER, &campaign));
        assert_eq!(seen["ruleset"]["Ashfall"]["AttributePoints"], 6);
        assert_eq!(seen["rulesetVersion"], version + 1);
        assert_eq!(ok(detail(&conn, ROGER, &campaign))["rulesetVersion"], version + 1);

        assert_eq!(
            refused(set_ruleset(&conn, KEDA, &campaign, ruleset(), version + 1)),
            Refusal::Conflict("template_followed")
        );
        assert_eq!(
            refused(set_template(&conn, KEDA, &campaign, &follow_doc(KEDA_VAULT, "absent"))),
            Refusal::Invalid(Rejection::new("unknown_template"))
        );
        let other = ok(create_invite(&conn, KEDA, &campaign, Role::Player, 1, 24));
        ok(join(&conn, IESHA, other["code"].as_str().unwrap()));
        assert_eq!(
            refused(set_template(&conn, IESHA, &campaign, &follow_doc(KEDA_VAULT, "t1"))),
            Refusal::Forbidden
        );

        conn.execute("UPDATE me_document SET deleted_at = 1 WHERE id = 't1'", [])
            .unwrap();
        let frozen = ok(detail(&conn, KEDA, &campaign));
        assert!(frozen["template"].is_null());
        assert_eq!(frozen["ruleset"]["Ashfall"]["AttributePoints"], 6);
        assert!(ok(set_ruleset(&conn, KEDA, &campaign, ruleset(), version + 1))["template"].is_null());
    }

    #[test]
    fn lien_rompu_quand_le_choix_part() {
        let conn = db();
        let campaign = table(&conn);
        vault(&conn, ROGER_VAULT, 2);
        document(&conn, ROGER_VAULT, ("t2", "template", "Lys d'Or"), &authored(5), 3);
        let roger_model = follow_doc(ROGER_VAULT, "t2");

        ok(set_template(&conn, ROGER, &campaign, &roger_model));
        assert_eq!(ok(detail(&conn, KEDA, &campaign))["template"]["chosenBy"], ROGER);
        ok(set_role(&conn, KEDA, &campaign, ROGER, Role::Player));
        let frozen = ok(detail(&conn, KEDA, &campaign));
        assert!(frozen["template"].is_null());
        assert_eq!(frozen["ruleset"]["Ashfall"]["AttributePoints"], 5);

        ok(set_role(&conn, KEDA, &campaign, ROGER, Role::Gm));
        ok(set_template(&conn, ROGER, &campaign, &roger_model));
        ok(remove_member(&conn, ROGER, &campaign, ROGER));
        assert!(ok(detail(&conn, KEDA, &campaign))["template"].is_null());

        ok(set_template(&conn, KEDA, &campaign, &roger_model));
        ok(remove_member(&conn, KEDA, &campaign, IESHA));
        assert!(!ok(detail(&conn, KEDA, &campaign))["template"].is_null());
        let unfollowed = ok(unfollow_template(&conn, KEDA, &campaign));
        assert!(unfollowed["template"].is_null());
        assert_eq!(unfollowed["ruleset"]["Ashfall"]["AttributePoints"], 5);
        assert_eq!(ruleset_of(&conn, KEDA, &campaign)["Name"], "Lys d'Or");
    }

    #[test]
    fn joueurs_du_modele() {
        let conn = db();
        let campaign = table(&conn);
        for (account, token) in [(KEDA_VAULT, 1), (IESHA_VAULT, 3), (VEEN_VAULT, 4), (ROGER_VAULT, 2)] {
            vault(&conn, account, token);
        }
        conn.execute(
            "INSERT INTO templates (code, data, created_at, permanent, version, creator_token_hash)
             VALUES ('7Y86DH', '{}', 0, 1, 1, ?1)",
            params![vec![1u8; 32]],
        )
        .unwrap();
        document(&conn, KEDA_VAULT, ("t1", "template", "Lys d'Or"), &authored(4), 1);
        document(&conn, KEDA_VAULT, ("t9", "template", "Brouillon"), &json!({ "Name": "Brouillon" }), 1);
        for (account, sheet) in [(IESHA_VAULT, Some("Éloïse")), (VEEN_VAULT, None)] {
            let (template_id, sheet_id) = ([account, "-t"].concat(), [account, "-s"].concat());
            document(&conn, account, (&template_id, "template", "Lys d'Or"), &ruleset(), 1);
            if let Some(name) = sheet {
                let data = json!({ "Name": name, "TemplateName": "Lys d'Or" });
                document(&conn, account, (&sheet_id, "sheet", name), &data, 1);
            }
        }
        let elsewhere = json!({ "Name": "Ailleurs", "TemplateName": "Autre" });
        document(&conn, IESHA_VAULT, ("i-s2", "sheet", "Ailleurs"), &elsewhere, 1);
        document(&conn, ROGER_VAULT, ("r-t", "template", "Lys d'Or"), &authored(4), 1);

        ok(set_template(&conn, KEDA, &campaign, &follow_doc(KEDA_VAULT, "t1")));
        let found = ok(model_players(&conn, KEDA, &campaign));
        assert_eq!(found["shared"], true);
        assert_eq!(found["model"], "Lys d'Or");
        assert_eq!(
            found["players"],
            json!([
                { "meAccount": IESHA_VAULT, "sheets": ["Éloïse"] },
                { "meAccount": VEEN_VAULT, "sheets": [] },
            ])
        );
        assert_eq!(refused(model_players(&conn, ROGER, &campaign)), Refusal::Forbidden);
        assert_eq!(refused(model_players(&conn, IESHA, &campaign)), Refusal::Forbidden);

        ok(set_template(&conn, KEDA, &campaign, &follow_doc(KEDA_VAULT, "t9")));
        assert_eq!(ok(model_players(&conn, KEDA, &campaign))["shared"], false);
        ok(set_template(&conn, ROGER, &campaign, &follow_doc(ROGER_VAULT, "r-t")));
        assert_eq!(ok(model_players(&conn, ROGER, &campaign))["shared"], false);
        ok(unfollow_template(&conn, KEDA, &campaign));
        assert_eq!(refused(model_players(&conn, KEDA, &campaign)), Refusal::Forbidden);
    }

    #[test]
    fn invitations_nominatives() {
        let conn = db();
        let campaign = id(&ok(create(&conn, KEDA, "Acte III", "", None, None)));
        let sent = ok(invite_player(&conn, KEDA, &campaign, IESHA));
        let code = sent["code"].as_str().unwrap().to_string();
        assert_eq!(sent["account"], IESHA);
        assert_eq!(ok(invite_player(&conn, KEDA, &campaign, IESHA))["code"], code.as_str());
        assert_eq!(ok(detail(&conn, KEDA, &campaign))["invites"][0]["account"], IESHA);

        let waiting = ok(super::invitations(&conn, IESHA).map(Ok));
        assert_eq!(waiting["invitations"][0]["code"], code.as_str());
        assert_eq!(waiting["invitations"][0]["campaign"]["name"], "Acte III");
        assert_eq!(waiting["invitations"][0]["invitedBy"], KEDA);
        assert_eq!(ok(super::invitations(&conn, VEEN).map(Ok))["invitations"], json!([]));

        assert_eq!(refused(join(&conn, VEEN, &code)), Refusal::NotFound);
        assert_eq!(refused(decline(&conn, VEEN, &code)), Refusal::NotFound);
        assert_eq!(ok(join(&conn, IESHA, &code.to_lowercase()))["role"], "player");
        assert_eq!(ok(super::invitations(&conn, IESHA).map(Ok))["invitations"], json!([]));
        assert_eq!(
            refused(invite_player(&conn, KEDA, &campaign, IESHA)),
            Refusal::Conflict("already_member")
        );
        assert_eq!(refused(invite_player(&conn, IESHA, &campaign, VEEN)), Refusal::Forbidden);

        let declined = ok(invite_player(&conn, KEDA, &campaign, VEEN));
        ok(decline(&conn, VEEN, declined["code"].as_str().unwrap()));
        assert_eq!(ok(super::invitations(&conn, VEEN).map(Ok))["invitations"], json!([]));
        assert!(ok(detail(&conn, KEDA, &campaign))["invites"]
            .as_array()
            .unwrap()
            .is_empty());

        for n in 0..MAX_ACTIVE_INVITES {
            ok(create_invite(&conn, KEDA, &campaign, Role::Player, 1, 24 + n as i64));
        }
        ok(invite_player(&conn, KEDA, &campaign, VEEN));
        ok(archive(&conn, KEDA, &campaign));
        assert_eq!(ok(super::invitations(&conn, VEEN).map(Ok))["invitations"], json!([]));
    }
}
