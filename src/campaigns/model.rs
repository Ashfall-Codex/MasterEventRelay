use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use super::rules::{self, Rejection};
use super::store::{Campaign, Followed};
use crate::accounts::{self, now_ms, MAX_DOCUMENT_SIZE};

/// Champs qui n'ont de sens que dans le coffre d'un MJ : un modèle recopié dans une campagne
/// n'est plus l'abonnement ni la publication de personne.
const VAULT_ONLY_FIELDS: [&str; 3] = ["IsSubscription", "SourceCode", "SourceVersion"];

/// Lignes lues au plus pour dresser la liste des joueurs d'un modèle.
const MAX_PLAYER_ROWS: i64 = 1000;

/// Modèle du coffre que l'on demande à une campagne de suivre.
pub struct Follow {
    pub account: String,
    pub document: String,
}

/// Un modèle tel que le recopie une campagne.
pub fn stored_template(template: &mut Value) -> Result<String, Rejection> {
    rules::normalize_template(template)?;
    if let Some(fields) = template.as_object_mut() {
        for field in VAULT_ONLY_FIELDS {
            fields.remove(field);
        }
    }
    let raw = template.to_string();
    if raw.len() > MAX_DOCUMENT_SIZE {
        return Err(Rejection::new("ruleset_too_large"));
    }
    Ok(raw)
}

struct Source {
    name: String,
    version: i64,
    ruleset: Result<String, Rejection>,
}

/// Le modèle du coffre, ou rien s'il a été supprimé ou n'est pas un modèle.
fn read_source(conn: &Connection, account: &str, document: &str) -> rusqlite::Result<Option<Source>> {
    let Some(doc) = accounts::get_document_by_id(conn, account, document)? else {
        return Ok(None);
    };
    if doc.kind != accounts::KIND_TEMPLATE {
        return Ok(None);
    }
    let mut data: Value = doc
        .data
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or(Value::Null);
    Ok(Some(Source {
        name: doc.name,
        version: doc.version,
        ruleset: stored_template(&mut data),
    }))
}

/// Fait suivre ce modèle à la campagne et en recopie aussitôt les règles.
pub fn follow(
    conn: &Connection,
    campaign_id: &str,
    chosen_by: &str,
    model: &Follow,
) -> rusqlite::Result<Result<(), Rejection>> {
    let Some(source) = read_source(conn, &model.account, &model.document)? else {
        return Ok(Err(Rejection::new("unknown_template")));
    };
    let ruleset = match source.ruleset {
        Ok(ruleset) => ruleset,
        Err(rejection) => return Ok(Err(rejection)),
    };
    conn.execute(
        "UPDATE campaign SET template_account = ?1, template_doc = ?2, template_by = ?3,
                template_version = ?4, ruleset = ?5, ruleset_version = ruleset_version + 1,
                updated_at = ?6
         WHERE id = ?7 AND archived_at IS NULL",
        params![
            model.account,
            model.document,
            chosen_by,
            source.version,
            ruleset,
            now_ms(),
            campaign_id
        ],
    )?;
    Ok(Ok(()))
}

/// La campagne garde ses règles telles quelles et cesse de suivre le modèle.
pub fn unfollow(conn: &Connection, campaign_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE campaign SET template_account = NULL, template_doc = NULL, template_by = NULL,
                template_version = 0
         WHERE id = ?1",
        params![campaign_id],
    )?;
    Ok(())
}

/// Le lien tombe si celui qui a choisi le modèle n'a plus le droit de changer les règles.
pub fn unfollow_if_chosen_by(conn: &Connection, campaign_id: &str, account: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE campaign SET template_account = NULL, template_doc = NULL, template_by = NULL,
                template_version = 0
         WHERE id = ?1 AND template_by = ?2",
        params![campaign_id, account],
    )?;
    Ok(())
}

/// Recopie dans la campagne la dernière version du modèle qu'elle suit. Un modèle supprimé
/// laisse la campagne sur la dernière version lue ; un modèle devenu illisible aussi, mais le
/// lien reste, et la prochaine version valable sera reprise.
pub fn refresh(conn: &Connection, campaign: &mut Campaign) -> rusqlite::Result<()> {
    let Some(followed) = campaign.followed.as_mut() else {
        return Ok(());
    };
    let Some(source) = read_source(conn, &followed.account, &followed.document)? else {
        unfollow(conn, &campaign.id)?;
        campaign.followed = None;
        return Ok(());
    };
    followed.name = source.name;
    if source.version == followed.version {
        return Ok(());
    }
    if let Ok(ruleset) = source.ruleset {
        conn.execute(
            "UPDATE campaign SET ruleset = ?1, template_version = ?2,
                    ruleset_version = ruleset_version + 1, updated_at = ?3
             WHERE id = ?4",
            params![ruleset, source.version, now_ms(), campaign.id],
        )?;
        campaign.ruleset = ruleset;
        campaign.ruleset_version += 1;
        followed.version = source.version;
    }
    Ok(())
}

/// Code de partage du modèle suivi, s'il a été publié depuis le coffre qui le porte. Un
/// modèle reçu d'un autre MJ n'en a pas : ses joueurs ne sont pas ceux de ce coffre.
pub fn share_code(conn: &Connection, followed: &Followed) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT t.code FROM me_document d
         JOIN me_account a ON a.id = d.account_id
         JOIN templates t ON t.code = json_extract(d.data, '$.SourceCode')
                         AND t.creator_token_hash = a.token_hash
         WHERE d.account_id = ?1 AND d.id = ?2 AND d.deleted_at IS NULL
           AND COALESCE(json_extract(d.data, '$.IsSubscription'), 0) = 0",
        params![followed.account, followed.document],
        |row| row.get(0),
    )
    .optional()
}

/// Coffre abonné à un modèle, avec les fiches qu'il y a rattachées.
pub struct Player {
    pub me_account: String,
    pub sheets: Vec<String>,
}

/// Les coffres abonnés à ce code de partage, sauf celui de l'auteur.
pub fn players(conn: &Connection, code: &str, author: &str) -> rusqlite::Result<Vec<Player>> {
    let mut stmt = conn.prepare(
        "SELECT t.account_id, s.name FROM me_document t
         LEFT JOIN me_document s ON s.account_id = t.account_id AND s.kind = 'sheet'
              AND s.deleted_at IS NULL AND json_extract(s.data, '$.TemplateName') = t.name
         WHERE t.kind = 'template' AND t.deleted_at IS NULL AND t.account_id <> ?2
           AND json_extract(t.data, '$.SourceCode') = ?1
           AND json_extract(t.data, '$.IsSubscription') = 1
         ORDER BY t.account_id, s.name
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![code, author, MAX_PLAYER_ROWS], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    let mut players: Vec<Player> = Vec::new();
    for row in rows {
        let (me_account, sheet) = row?;
        match players.last_mut() {
            Some(last) if last.me_account == me_account => last.sheets.extend(sheet),
            _ => players.push(Player {
                me_account,
                sheets: sheet.into_iter().collect(),
            }),
        }
    }
    for player in &mut players {
        player.sheets.dedup();
    }
    Ok(players)
}
