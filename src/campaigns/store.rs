use rand::Rng;
use rusqlite::{params, Connection, OptionalExtension, Row};

use super::access::Role;
use crate::accounts::now_ms;

const HEX_CHARS: &[u8] = b"0123456789abcdef";
const CODE_CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const ID_LENGTH: usize = 32;
const CODE_LENGTH: usize = 8;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS campaign (
        id               TEXT PRIMARY KEY,
        name             TEXT NOT NULL,
        description      TEXT NOT NULL DEFAULT '',
        ruleset          TEXT NOT NULL,
        ruleset_version  INTEGER NOT NULL DEFAULT 1,
        version          INTEGER NOT NULL DEFAULT 1,
        created_by       TEXT NOT NULL,
        created_at       INTEGER NOT NULL,
        updated_at       INTEGER NOT NULL,
        archived_at      INTEGER
    );

    CREATE TABLE IF NOT EXISTS campaign_member (
        campaign_id  TEXT NOT NULL,
        account      TEXT NOT NULL,
        role         INTEGER NOT NULL,
        joined_at    INTEGER NOT NULL,
        PRIMARY KEY (campaign_id, account)
    );

    CREATE INDEX IF NOT EXISTS idx_campaign_member_account
        ON campaign_member(account);

    CREATE TABLE IF NOT EXISTS campaign_invite (
        code         TEXT PRIMARY KEY,
        campaign_id  TEXT NOT NULL,
        role         INTEGER NOT NULL,
        created_by   TEXT NOT NULL,
        created_at   INTEGER NOT NULL,
        expires_at   INTEGER NOT NULL,
        max_uses     INTEGER NOT NULL,
        uses         INTEGER NOT NULL DEFAULT 0
    );

    CREATE INDEX IF NOT EXISTS idx_campaign_invite_campaign
        ON campaign_invite(campaign_id);

    CREATE TABLE IF NOT EXISTS campaign_sheet (
        id           TEXT PRIMARY KEY,
        campaign_id  TEXT NOT NULL,
        account      TEXT NOT NULL,
        name         TEXT NOT NULL,
        data         TEXT NOT NULL,
        xp           INTEGER NOT NULL DEFAULT 0,
        version      INTEGER NOT NULL DEFAULT 1,
        created_at   INTEGER NOT NULL,
        updated_at   INTEGER NOT NULL,
        deleted_at   INTEGER,
        vault_xp     INTEGER NOT NULL DEFAULT 0
    );

    CREATE INDEX IF NOT EXISTS idx_campaign_sheet_campaign
        ON campaign_sheet(campaign_id);
    CREATE INDEX IF NOT EXISTS idx_campaign_sheet_account
        ON campaign_sheet(account);

    CREATE TABLE IF NOT EXISTS campaign_xp (
        id           INTEGER PRIMARY KEY AUTOINCREMENT,
        sheet_id     TEXT NOT NULL,
        delta        INTEGER NOT NULL,
        reason       TEXT NOT NULL,
        granted_by   TEXT NOT NULL,
        request_key  TEXT NOT NULL,
        created_at   INTEGER NOT NULL,
        UNIQUE (sheet_id, request_key)
    );";

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA)?;
    add_columns(conn)
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        params![table, column],
        |row| row.get(0),
    )
}

/// Colonnes venues après la création des tables : le compte Ashfall derrière un compte du
/// plugin, le modèle du coffre que suit une campagne, le destinataire d'une invitation,
/// l'expérience qu'indiquait une fiche reprise du coffre.
fn add_columns(conn: &Connection) -> rusqlite::Result<()> {
    if !has_column(conn, "me_account", "ashfall_account")? {
        conn.execute_batch(
            "ALTER TABLE me_account ADD COLUMN ashfall_account TEXT;
             ALTER TABLE me_account ADD COLUMN ashfall_checked_at INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if !has_column(conn, "campaign", "template_doc")? {
        conn.execute_batch(
            "ALTER TABLE campaign ADD COLUMN template_account TEXT;
             ALTER TABLE campaign ADD COLUMN template_doc TEXT;
             ALTER TABLE campaign ADD COLUMN template_by TEXT;
             ALTER TABLE campaign ADD COLUMN template_version INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if !has_column(conn, "campaign_invite", "account")? {
        conn.execute_batch(
            "ALTER TABLE campaign_invite ADD COLUMN account TEXT;
             CREATE INDEX IF NOT EXISTS idx_campaign_invite_account ON campaign_invite(account);",
        )?;
    }
    if !has_column(conn, "campaign_sheet", "vault_xp")? {
        conn.execute_batch(
            "ALTER TABLE campaign_sheet ADD COLUMN vault_xp INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    Ok(())
}

fn random(chars: &[u8], length: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..length)
        .filter_map(|_| chars.get(rng.gen_range(0..chars.len())))
        .map(|&c| c as char)
        .collect()
}

fn role(row: &Row, index: usize) -> rusqlite::Result<Role> {
    Ok(Role::from_db(row.get(index)?).unwrap_or(Role::Player))
}

pub struct Campaign {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Règles en vigueur. Pour une campagne qui suit un modèle, dernière version lue du coffre.
    pub ruleset: String,
    pub ruleset_version: i64,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub followed: Option<Followed>,
}

/// Modèle du coffre que suit une campagne.
pub struct Followed {
    /// Compte du plugin dont le coffre porte le modèle.
    pub account: String,
    pub document: String,
    /// Membre qui l'a choisi : le lien tombe s'il quitte la campagne ou redevient joueur.
    pub chosen_by: String,
    /// Version du document recopiée dans `ruleset`.
    pub version: i64,
    /// Nom actuel du modèle, lu dans le coffre.
    pub name: String,
}

fn campaign_row(row: &Row) -> rusqlite::Result<Campaign> {
    let account: Option<String> = row.get(8)?;
    let document: Option<String> = row.get(9)?;
    let chosen_by: Option<String> = row.get(10)?;
    let version: i64 = row.get(11)?;
    let followed = match (account, document, chosen_by) {
        (Some(account), Some(document), Some(chosen_by)) => Some(Followed {
            account,
            document,
            chosen_by,
            version,
            name: String::new(),
        }),
        _ => None,
    };
    Ok(Campaign {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        ruleset: row.get(3)?,
        ruleset_version: row.get(4)?,
        version: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        followed,
    })
}

pub struct Membership {
    pub campaign: Campaign,
    pub role: Role,
    pub members: i64,
    pub sheets: i64,
}

pub struct Member {
    pub account: String,
    pub role: Role,
    pub joined_at: i64,
}

pub struct Invite {
    pub code: String,
    pub campaign_id: String,
    pub role: Role,
    pub created_by: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub max_uses: i64,
    pub uses: i64,
    /// Seul compte qui peut s'en servir. Absent pour un code à donner.
    pub account: Option<String>,
}

fn invite_row(row: &Row) -> rusqlite::Result<Invite> {
    Ok(Invite {
        code: row.get(0)?,
        campaign_id: row.get(1)?,
        role: role(row, 2)?,
        created_by: row.get(3)?,
        created_at: row.get(4)?,
        expires_at: row.get(5)?,
        max_uses: row.get(6)?,
        uses: row.get(7)?,
        account: row.get(8)?,
    })
}

pub struct Sheet {
    pub id: String,
    pub account: String,
    pub name: String,
    pub data: String,
    pub xp: i64,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    /// Expérience qu'indiquait la fiche reprise du coffre, tant que son registre est vide :
    /// celle qu'un MJ n'a pas encore inscrite. 0 pour une fiche neuve.
    pub pending_xp: i64,
}

fn sheet_row(row: &Row) -> rusqlite::Result<Sheet> {
    Ok(Sheet {
        id: row.get(0)?,
        account: row.get(1)?,
        name: row.get(2)?,
        data: row.get(3)?,
        xp: row.get(4)?,
        version: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        pending_xp: row.get(8)?,
    })
}

pub struct XpEntry {
    pub id: i64,
    pub delta: i64,
    pub reason: String,
    pub granted_by: String,
    pub created_at: i64,
}

pub fn role_of(
    conn: &Connection,
    campaign_id: &str,
    account: &str,
) -> rusqlite::Result<Option<Role>> {
    conn.query_row(
        "SELECT m.role FROM campaign_member m JOIN campaign c ON c.id = m.campaign_id
         WHERE m.campaign_id = ?1 AND m.account = ?2 AND c.archived_at IS NULL",
        params![campaign_id, account],
        |row| role(row, 0),
    )
    .optional()
}

pub fn campaign(conn: &Connection, id: &str) -> rusqlite::Result<Option<Campaign>> {
    conn.query_row(
        "SELECT id, name, description, ruleset, ruleset_version, version, created_at, updated_at,
                template_account, template_doc, template_by, template_version
         FROM campaign WHERE id = ?1 AND archived_at IS NULL",
        params![id],
        campaign_row,
    )
    .optional()
}

pub fn memberships(conn: &Connection, account: &str) -> rusqlite::Result<Vec<Membership>> {
    let mut stmt = conn.prepare(
        "SELECT c.id, c.name, c.description, c.ruleset, c.ruleset_version, c.version,
                c.created_at, c.updated_at, c.template_account, c.template_doc, c.template_by,
                c.template_version, m.role,
                (SELECT COUNT(*) FROM campaign_member x WHERE x.campaign_id = c.id),
                (SELECT COUNT(*) FROM campaign_sheet s
                  WHERE s.campaign_id = c.id AND s.deleted_at IS NULL)
         FROM campaign c JOIN campaign_member m ON m.campaign_id = c.id
         WHERE m.account = ?1 AND c.archived_at IS NULL
         ORDER BY c.name COLLATE NOCASE, c.id",
    )?;
    let rows = stmt.query_map(params![account], |row| {
        Ok(Membership {
            campaign: campaign_row(row)?,
            role: role(row, 12)?,
            members: row.get(13)?,
            sheets: row.get(14)?,
        })
    })?;
    rows.collect()
}

pub fn count_owned(conn: &Connection, account: &str) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT COUNT(*) FROM campaign_member m JOIN campaign c ON c.id = m.campaign_id
         WHERE m.account = ?1 AND m.role = ?2 AND c.archived_at IS NULL",
        params![account, Role::Owner.to_db()],
        |row| row.get(0),
    )
}

pub fn insert_campaign(
    conn: &Connection,
    account: &str,
    name: &str,
    description: &str,
    ruleset: &str,
) -> rusqlite::Result<String> {
    let id = random(HEX_CHARS, ID_LENGTH);
    let now = now_ms();
    conn.execute(
        "INSERT INTO campaign (id, name, description, ruleset, created_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![id, name, description, ruleset, account, now],
    )?;
    add_member(conn, &id, account, Role::Owner)?;
    Ok(id)
}

pub fn update_campaign(
    conn: &Connection,
    id: &str,
    name: &str,
    description: &str,
    expected_version: i64,
) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE campaign SET name = ?1, description = ?2, version = version + 1, updated_at = ?3
         WHERE id = ?4 AND version = ?5 AND archived_at IS NULL",
        params![name, description, now_ms(), id, expected_version],
    )?;
    Ok(changed == 1)
}

pub fn update_ruleset(
    conn: &Connection,
    id: &str,
    ruleset: &str,
    expected_version: i64,
) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE campaign SET ruleset = ?1, ruleset_version = ruleset_version + 1, updated_at = ?2
         WHERE id = ?3 AND ruleset_version = ?4 AND archived_at IS NULL",
        params![ruleset, now_ms(), id, expected_version],
    )?;
    Ok(changed == 1)
}

pub fn archive_campaign(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    let now = now_ms();
    conn.execute(
        "UPDATE campaign SET archived_at = ?1, updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    conn.execute(
        "DELETE FROM campaign_invite WHERE campaign_id = ?1",
        params![id],
    )?;
    Ok(())
}

pub fn members(conn: &Connection, campaign_id: &str) -> rusqlite::Result<Vec<Member>> {
    let mut stmt = conn.prepare(
        "SELECT account, role, joined_at FROM campaign_member
         WHERE campaign_id = ?1 ORDER BY role DESC, joined_at, account",
    )?;
    let rows = stmt.query_map(params![campaign_id], |row| {
        Ok(Member {
            account: row.get(0)?,
            role: role(row, 1)?,
            joined_at: row.get(2)?,
        })
    })?;
    rows.collect()
}

pub fn count_owners(conn: &Connection, campaign_id: &str) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT COUNT(*) FROM campaign_member WHERE campaign_id = ?1 AND role = ?2",
        params![campaign_id, Role::Owner.to_db()],
        |row| row.get(0),
    )
}

pub fn add_member(
    conn: &Connection,
    campaign_id: &str,
    account: &str,
    role: Role,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO campaign_member (campaign_id, account, role, joined_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![campaign_id, account, role.to_db(), now_ms()],
    )?;
    Ok(())
}

pub fn set_role(
    conn: &Connection,
    campaign_id: &str,
    account: &str,
    role: Role,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE campaign_member SET role = ?1 WHERE campaign_id = ?2 AND account = ?3",
        params![role.to_db(), campaign_id, account],
    )?;
    Ok(())
}

pub fn remove_member(conn: &Connection, campaign_id: &str, account: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM campaign_member WHERE campaign_id = ?1 AND account = ?2",
        params![campaign_id, account],
    )?;
    Ok(())
}

pub fn insert_invite(
    conn: &Connection,
    campaign_id: &str,
    role: Role,
    created_by: &str,
    max_uses: i64,
    lifetime_ms: i64,
    account: Option<&str>,
) -> rusqlite::Result<Invite> {
    let now = now_ms();
    let code = loop {
        let candidate = random(CODE_CHARS, CODE_LENGTH);
        let taken: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM campaign_invite WHERE code = ?1)",
            params![candidate],
            |row| row.get(0),
        )?;
        if !taken {
            break candidate;
        }
    };
    conn.execute(
        "INSERT INTO campaign_invite
            (code, campaign_id, role, created_by, created_at, expires_at, max_uses, account)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![code, campaign_id, role.to_db(), created_by, now, now + lifetime_ms, max_uses, account],
    )?;
    Ok(Invite {
        code,
        campaign_id: campaign_id.to_string(),
        role,
        created_by: created_by.to_string(),
        created_at: now,
        expires_at: now + lifetime_ms,
        max_uses,
        uses: 0,
        account: account.map(str::to_string),
    })
}

/// Invitations encore utilisables. Les codes expirés sont retirés au passage ; un code épuisé
/// reste jusqu'à son expiration, pour reconnaître le membre qui le rejoue.
pub fn invites(conn: &Connection, campaign_id: &str) -> rusqlite::Result<Vec<Invite>> {
    conn.execute(
        "DELETE FROM campaign_invite WHERE campaign_id = ?1 AND expires_at <= ?2",
        params![campaign_id, now_ms()],
    )?;
    let mut stmt = conn.prepare(
        "SELECT code, campaign_id, role, created_by, created_at, expires_at, max_uses, uses, account
         FROM campaign_invite WHERE campaign_id = ?1 AND uses < max_uses
         ORDER BY created_at, code",
    )?;
    let rows = stmt.query_map(params![campaign_id], invite_row)?;
    rows.collect()
}

pub fn invite(conn: &Connection, code: &str) -> rusqlite::Result<Option<Invite>> {
    conn.query_row(
        "SELECT code, campaign_id, role, created_by, created_at, expires_at, max_uses, uses, account
         FROM campaign_invite WHERE code = ?1 AND expires_at > ?2",
        params![code, now_ms()],
        invite_row,
    )
    .optional()
}

pub fn use_invite(conn: &Connection, code: &str) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE campaign_invite SET uses = uses + 1
         WHERE code = ?1 AND expires_at > ?2 AND uses < max_uses",
        params![code, now_ms()],
    )?;
    Ok(changed == 1)
}

/// Invitations adressées à ce compte et encore valables, pour des campagnes dont il n'est pas
/// membre. Chacune vient avec le nom de sa campagne.
pub fn invites_for(conn: &Connection, account: &str) -> rusqlite::Result<Vec<(Invite, String)>> {
    let mut stmt = conn.prepare(
        "SELECT i.code, i.campaign_id, i.role, i.created_by, i.created_at, i.expires_at,
                i.max_uses, i.uses, i.account, c.name
         FROM campaign_invite i JOIN campaign c ON c.id = i.campaign_id
         WHERE i.account = ?1 AND i.expires_at > ?2 AND i.uses < i.max_uses
           AND c.archived_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM campaign_member m
                           WHERE m.campaign_id = i.campaign_id AND m.account = ?1)
         ORDER BY i.created_at, i.code",
    )?;
    let rows = stmt.query_map(params![account, now_ms()], |row| {
        Ok((invite_row(row)?, row.get(9)?))
    })?;
    rows.collect()
}

pub fn delete_invite_for(conn: &Connection, code: &str, account: &str) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "DELETE FROM campaign_invite WHERE code = ?1 AND account = ?2",
        params![code, account],
    )?;
    Ok(changed == 1)
}

pub fn delete_invite(conn: &Connection, campaign_id: &str, code: &str) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "DELETE FROM campaign_invite WHERE campaign_id = ?1 AND code = ?2",
        params![campaign_id, code],
    )?;
    Ok(changed == 1)
}

/// Fiches vivantes d'une campagne, ou d'un seul de ses membres.
pub fn sheets(
    conn: &Connection,
    campaign_id: &str,
    account: Option<&str>,
) -> rusqlite::Result<Vec<Sheet>> {
    let mut stmt = conn.prepare(
        "SELECT id, account, name, data, xp, version, created_at, updated_at,
            CASE WHEN EXISTS (SELECT 1 FROM campaign_xp x WHERE x.sheet_id = campaign_sheet.id)
                THEN 0 ELSE vault_xp END
         FROM campaign_sheet
         WHERE campaign_id = ?1 AND deleted_at IS NULL AND (?2 IS NULL OR account = ?2)
         ORDER BY name COLLATE NOCASE, id",
    )?;
    let rows = stmt.query_map(params![campaign_id, account], sheet_row)?;
    rows.collect()
}

pub fn sheet(conn: &Connection, campaign_id: &str, id: &str) -> rusqlite::Result<Option<Sheet>> {
    conn.query_row(
        "SELECT id, account, name, data, xp, version, created_at, updated_at,
            CASE WHEN EXISTS (SELECT 1 FROM campaign_xp x WHERE x.sheet_id = campaign_sheet.id)
                THEN 0 ELSE vault_xp END
         FROM campaign_sheet
         WHERE campaign_id = ?1 AND id = ?2 AND deleted_at IS NULL",
        params![campaign_id, id],
        sheet_row,
    )
    .optional()
}

pub fn insert_sheet(
    conn: &Connection,
    campaign_id: &str,
    account: &str,
    name: &str,
    data: &str,
    vault_xp: i64,
) -> rusqlite::Result<String> {
    let id = random(HEX_CHARS, ID_LENGTH);
    conn.execute(
        "INSERT INTO campaign_sheet
             (id, campaign_id, account, name, data, created_at, updated_at, vault_xp)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
        params![id, campaign_id, account, name, data, now_ms(), vault_xp],
    )?;
    Ok(id)
}

pub fn update_sheet(
    conn: &Connection,
    id: &str,
    name: &str,
    data: &str,
    expected_version: i64,
) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE campaign_sheet SET name = ?1, data = ?2, version = version + 1, updated_at = ?3
         WHERE id = ?4 AND version = ?5 AND deleted_at IS NULL",
        params![name, data, now_ms(), id, expected_version],
    )?;
    Ok(changed == 1)
}

pub fn delete_sheet(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    let now = now_ms();
    conn.execute(
        "UPDATE campaign_sheet SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    Ok(())
}

pub enum XpWrite {
    Added(i64),
    /// Cette demande a déjà été enregistrée : rien n'est ajouté, le total est inchangé.
    Duplicate(i64),
    BelowZero,
}

/// Ajoute une ligne au registre et met le total de la fiche à jour. À appeler dans une
/// transaction : les deux écritures vont ensemble.
pub fn add_xp(
    conn: &Connection,
    sheet: &Sheet,
    delta: i64,
    reason: &str,
    granted_by: &str,
    request_key: &str,
) -> rusqlite::Result<XpWrite> {
    let known: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM campaign_xp WHERE sheet_id = ?1 AND request_key = ?2)",
        params![sheet.id, request_key],
        |row| row.get(0),
    )?;
    if known {
        return Ok(XpWrite::Duplicate(sheet.xp));
    }
    let total = sheet.xp + delta;
    if total < 0 {
        return Ok(XpWrite::BelowZero);
    }
    let now = now_ms();
    conn.execute(
        "INSERT INTO campaign_xp (sheet_id, delta, reason, granted_by, request_key, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![sheet.id, delta, reason, granted_by, request_key, now],
    )?;
    conn.execute(
        "UPDATE campaign_sheet SET xp = ?1, updated_at = ?2 WHERE id = ?3",
        params![total, now, sheet.id],
    )?;
    Ok(XpWrite::Added(total))
}

pub fn xp_entries(conn: &Connection, sheet_id: &str, limit: i64) -> rusqlite::Result<Vec<XpEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, delta, reason, granted_by, created_at FROM campaign_xp
         WHERE sheet_id = ?1 ORDER BY id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![sheet_id, limit], |row| {
        Ok(XpEntry {
            id: row.get(0)?,
            delta: row.get(1)?,
            reason: row.get(2)?,
            granted_by: row.get(3)?,
            created_at: row.get(4)?,
        })
    })?;
    rows.collect()
}

pub struct PluginAccount {
    pub id: String,
    /// Dernier compte Ashfall connu pour cette installation du plugin.
    pub ashfall_account: Option<String>,
    /// Instant où Connect l'a confirmé pour la dernière fois.
    pub checked_at: i64,
}

pub fn plugin_account(
    conn: &Connection,
    token_hash: &[u8],
) -> rusqlite::Result<Option<PluginAccount>> {
    conn.query_row(
        "SELECT id, ashfall_account, ashfall_checked_at FROM me_account WHERE token_hash = ?1",
        params![token_hash],
        |row| {
            Ok(PluginAccount {
                id: row.get(0)?,
                ashfall_account: row.get(1)?,
                checked_at: row.get(2)?,
            })
        },
    )
    .optional()
}

pub fn set_ashfall_link(
    conn: &Connection,
    me_account: &str,
    ashfall_account: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE me_account SET ashfall_account = ?1, ashfall_checked_at = ?2 WHERE id = ?3",
        params![ashfall_account, now_ms(), me_account],
    )?;
    Ok(())
}
