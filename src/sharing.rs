//! Modèle partagé publié depuis le coffre de son auteur, sans passer par le plugin, et état
//! des fiches qui s'appuient dessus.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::accounts::{self, UpsertOutcome};
use crate::http::templates::TEMPLATE_MAX_SIZE;

const MAX_SHEET_ROWS: i64 = 1000;

/// Champs propres à la copie d'un coffre : l'abonné les pose lui-même à la réception.
const LOCAL_FIELDS: [&str; 4] = ["SourceCode", "SourceVersion", "IsSubscription", "permanent"];

pub enum PublishOutcome {
    Published {
        code: String,
        version: i64,
        name: String,
    },
    NotFound,
    NotShared,
    NotAuthor,
    CodeGone,
    TooLarge,
}

struct Authored {
    doc: accounts::Document,
    data: Map<String, Value>,
}

fn authored_template(
    conn: &Connection,
    account: &str,
    doc_id: &str,
) -> rusqlite::Result<Option<Authored>> {
    let Some(doc) = accounts::get_document_by_id(conn, account, doc_id)? else {
        return Ok(None);
    };
    if doc.kind != "template" {
        return Ok(None);
    }
    let parsed = doc
        .data
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let Some(Value::Object(data)) = parsed else {
        return Ok(None);
    };
    Ok(Some(Authored { doc, data }))
}

/// Code de partage du modèle si ce coffre l'a publié : `Err` dit pourquoi il ne l'est pas.
fn owned_code(
    conn: &Connection,
    account: &str,
    data: &Map<String, Value>,
) -> rusqlite::Result<Result<String, PublishOutcome>> {
    if data
        .get("IsSubscription")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(Err(PublishOutcome::NotAuthor));
    }
    let code = data
        .get("SourceCode")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if code.is_empty() {
        return Ok(Err(PublishOutcome::NotShared));
    }
    let owner: Option<bool> = conn
        .query_row(
            "SELECT COALESCE(t.creator_token_hash = a.token_hash, 0)
             FROM templates t JOIN me_account a ON a.id = ?2 WHERE t.code = ?1",
            params![code, account],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match owner {
        None => Err(PublishOutcome::CodeGone),
        Some(false) => Err(PublishOutcome::NotAuthor),
        Some(true) => Ok(code.to_string()),
    })
}

/// Publie la version du coffre sous son code de partage, comme le bouton « Publier » du plugin,
/// règles de progression comprises. La copie du coffre prend le nouveau numéro de version.
pub fn publish(conn: &Connection, account: &str, doc_id: &str) -> rusqlite::Result<PublishOutcome> {
    let Some(Authored { doc, mut data }) = authored_template(conn, account, doc_id)? else {
        return Ok(PublishOutcome::NotFound);
    };
    let code = match owned_code(conn, account, &data)? {
        Ok(code) => code,
        Err(refusal) => return Ok(refusal),
    };

    let mut payload = data.clone();
    for key in LOCAL_FIELDS {
        payload.remove(key);
    }
    payload.insert("Name".into(), Value::String(doc.name.clone()));
    let payload = Value::Object(payload).to_string();
    if payload.len() > TEMPLATE_MAX_SIZE {
        return Ok(PublishOutcome::TooLarge);
    }

    let tx = conn.unchecked_transaction()?;
    let version: i64 = tx.query_row(
        "UPDATE templates SET data = ?1, version = version + 1 WHERE code = ?2 RETURNING version",
        params![payload, code],
        |row| row.get(0),
    )?;
    data.insert("SourceVersion".into(), json!(version));
    match accounts::upsert_document(
        &tx,
        account,
        "template",
        &doc.name,
        &Value::Object(data).to_string(),
    )? {
        UpsertOutcome::Saved(_) => {}
        UpsertOutcome::QuotaExceeded => return Ok(PublishOutcome::NotFound),
    }
    tx.commit()?;
    Ok(PublishOutcome::Published {
        code,
        version,
        name: doc.name,
    })
}

pub struct SheetState {
    pub name: String,
    pub mine: bool,
    pub distributed: bool,
}

pub struct Audience {
    pub code: Option<String>,
    pub version: Option<i64>,
    pub subscribers: usize,
    pub up_to_date: usize,
    pub sheets: Vec<SheetState>,
}

impl Audience {
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "version": self.version,
            "subscribers": self.subscribers,
            "upToDate": self.up_to_date,
            "sheets": self.sheets.iter().map(|s| json!({
                "name": s.name, "mine": s.mine, "distributed": s.distributed,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Une fiche a sa répartition dès qu'un point d'attribut ou de compétence est placé : ses
/// anciennes stats ne servent plus à rien.
fn distributed(raw: &str) -> bool {
    let Ok(sheet) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let placed = |key: &str| {
        sheet
            .pointer(&format!("/Ashfall/{key}"))
            .and_then(Value::as_object)
            .is_some_and(|points| points.values().any(|v| v.as_i64().unwrap_or(0) > 0))
    };
    placed("Attributes") || placed("Skills")
}

fn own_sheets(
    conn: &Connection,
    account: &str,
    template: &str,
) -> rusqlite::Result<Vec<SheetState>> {
    let mut stmt = conn.prepare(
        "SELECT name, data FROM me_document
         WHERE account_id = ?1 AND kind = 'sheet' AND deleted_at IS NULL
           AND json_extract(data, '$.TemplateName') = ?2
         ORDER BY name LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![account, template, MAX_SHEET_ROWS], |row| {
        let data: String = row.get(1)?;
        Ok(SheetState {
            name: row.get(0)?,
            mine: true,
            distributed: distributed(&data),
        })
    })?;
    rows.collect()
}

/// Coffres abonnés à ce code et leurs fiches : le nombre de coffres, ceux qui ont la version
/// publiée, et pour chaque fiche si sa répartition est faite.
fn subscribers(
    conn: &Connection,
    code: &str,
    author: &str,
    version: i64,
) -> rusqlite::Result<(usize, usize, Vec<SheetState>)> {
    let mut stmt = conn.prepare(
        "SELECT t.account_id, COALESCE(json_extract(t.data, '$.SourceVersion'), 0), s.name, s.data
         FROM me_document t
         LEFT JOIN me_document s ON s.account_id = t.account_id AND s.kind = 'sheet'
              AND s.deleted_at IS NULL AND json_extract(s.data, '$.TemplateName') = t.name
         WHERE t.kind = 'template' AND t.deleted_at IS NULL AND t.account_id <> ?2
           AND json_extract(t.data, '$.SourceCode') = ?1
           AND json_extract(t.data, '$.IsSubscription') = 1
         ORDER BY t.account_id, s.name
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![code, author, MAX_SHEET_ROWS], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?;

    let (mut vaults, mut up_to_date, mut sheets) = (0, 0, Vec::new());
    let mut previous: Option<String> = None;
    for row in rows {
        let (vault, vault_version, name, data) = row?;
        if previous.as_deref() != Some(vault.as_str()) {
            vaults += 1;
            if vault_version >= version {
                up_to_date += 1;
            }
            previous = Some(vault);
        }
        if let Some(name) = name {
            let distributed = data.as_deref().is_some_and(distributed);
            sheets.push(SheetState {
                name,
                mine: false,
                distributed,
            });
        }
    }
    Ok((vaults, up_to_date, sheets))
}

/// État des fiches rattachées à ce modèle : celles du coffre, et celles des abonnés si le
/// coffre a publié le modèle. `None` : pas un modèle de ce coffre.
pub fn audience(
    conn: &Connection,
    account: &str,
    doc_id: &str,
) -> rusqlite::Result<Option<Audience>> {
    let Some(Authored { doc, data }) = authored_template(conn, account, doc_id)? else {
        return Ok(None);
    };
    let mut audience = Audience {
        code: None,
        version: None,
        subscribers: 0,
        up_to_date: 0,
        sheets: own_sheets(conn, account, &doc.name)?,
    };
    let Ok(code) = owned_code(conn, account, &data)? else {
        return Ok(Some(audience));
    };
    let version: i64 = conn.query_row(
        "SELECT version FROM templates WHERE code = ?1",
        params![code],
        |row| row.get(0),
    )?;
    let (vaults, up_to_date, sheets) = subscribers(conn, &code, account, version)?;
    audience.code = Some(code);
    audience.version = Some(version);
    audience.subscribers = vaults;
    audience.up_to_date = up_to_date;
    audience.sheets.extend(sheets);
    Ok(Some(audience))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEDA: &str = "ME-KEDA0001";
    const ROGER: &str = "ME-ROGER001";
    const IESHA: &str = "ME-IESHA001";
    const VEEN: &str = "ME-VEEN0001";

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init_db(&conn).unwrap();
        accounts::init_schema(&conn).unwrap();
        for (account, token) in [(KEDA, 1u8), (ROGER, 2), (IESHA, 3), (VEEN, 4)] {
            conn.execute(
                "INSERT INTO me_account (id, token_hash, created_at, last_seen_at) VALUES (?1, ?2, 0, 0)",
                params![account, vec![token; 32]],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO templates (code, data, created_at, permanent, version, creator_token_hash)
             VALUES ('7Y86DH', '{\"Name\":\"Lys d''Or\"}', 0, 1, 6, ?1)",
            params![vec![1u8; 32]],
        )
        .unwrap();
        conn
    }

    fn document(conn: &Connection, account: &str, id: &str, kind: &str, name: &str, data: Value) {
        conn.execute(
            "INSERT INTO me_document (id, account_id, kind, name, data, version, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, 0)",
            params![id, account, kind, name, data.to_string()],
        )
        .unwrap();
    }

    fn lys(extra: Value) -> Value {
        let mut t = json!({
            "Name": "Lys d'Or",
            "DiceMax": 20,
            "SourceCode": "7Y86DH",
            "SourceVersion": 6,
            "IsSubscription": false,
            "StatDefinitions": [{ "Id": "a0000001", "Name": "Force", "DefaultValue": 0 }],
            "Ashfall": { "Enabled": true, "Classes": [{ "Id": "c1", "Name": "Chevalier / Paladin" }] },
        });
        if let (Some(t), Some(extra)) = (t.as_object_mut(), extra.as_object()) {
            t.extend(extra.clone());
        }
        t
    }

    fn subscription(version: i64) -> Value {
        json!({ "Name": "Lys d'Or", "SourceCode": "7Y86DH", "SourceVersion": version, "IsSubscription": true })
    }

    fn sheet(points: Value) -> Value {
        json!({ "Name": "x", "TemplateName": "Lys d'Or", "Ashfall": { "Attributes": points, "Skills": {} } })
    }

    fn published(conn: &Connection) -> (Value, i64) {
        conn.query_row(
            "SELECT data, version FROM templates WHERE code = '7Y86DH'",
            [],
            |row| {
                Ok((
                    serde_json::from_str(&row.get::<_, String>(0)?).unwrap(),
                    row.get(1)?,
                ))
            },
        )
        .unwrap()
    }

    #[test]
    fn publication_complete_depuis_le_coffre() {
        let conn = db();
        document(
            &conn,
            KEDA,
            "doc-lys",
            "template",
            "Lys d'Or",
            lys(json!({ "permanent": true })),
        );

        let PublishOutcome::Published {
            code,
            version,
            name,
        } = publish(&conn, KEDA, "doc-lys").unwrap()
        else {
            panic!("publication refusée");
        };
        assert_eq!(
            (code.as_str(), version, name.as_str()),
            ("7Y86DH", 7, "Lys d'Or")
        );

        let (data, stored) = published(&conn);
        assert_eq!(stored, 7);
        assert_eq!(data["Ashfall"]["Classes"][0]["Name"], "Chevalier / Paladin");
        assert_eq!(data["DiceMax"], 20);
        for key in LOCAL_FIELDS {
            assert!(data.get(key).is_none(), "{key} ne doit pas partir");
        }

        let copy = accounts::get_document_by_id(&conn, KEDA, "doc-lys")
            .unwrap()
            .unwrap();
        let copy: Value = serde_json::from_str(copy.data.as_deref().unwrap()).unwrap();
        assert_eq!(copy["SourceVersion"], 7);
        assert_eq!(copy["SourceCode"], "7Y86DH");
    }

    #[test]
    fn publication_refusee_hors_auteur() {
        let conn = db();
        document(
            &conn,
            ROGER,
            "doc-copie",
            "template",
            "Lys d'Or",
            subscription(6),
        );
        document(
            &conn,
            IESHA,
            "doc-vol",
            "template",
            "Lys d'Or",
            lys(json!({})),
        );
        document(
            &conn,
            VEEN,
            "doc-perso",
            "template",
            "Perso",
            lys(json!({ "SourceCode": "" })),
        );
        document(
            &conn,
            VEEN,
            "doc-perdu",
            "template",
            "Perdu",
            lys(json!({ "SourceCode": "ZZZZZZ" })),
        );
        document(
            &conn,
            KEDA,
            "doc-fiche",
            "sheet",
            "Lucien",
            sheet(json!({})),
        );

        assert!(matches!(
            publish(&conn, ROGER, "doc-copie").unwrap(),
            PublishOutcome::NotAuthor
        ));
        assert!(matches!(
            publish(&conn, IESHA, "doc-vol").unwrap(),
            PublishOutcome::NotAuthor
        ));
        assert!(matches!(
            publish(&conn, VEEN, "doc-perso").unwrap(),
            PublishOutcome::NotShared
        ));
        assert!(matches!(
            publish(&conn, VEEN, "doc-perdu").unwrap(),
            PublishOutcome::CodeGone
        ));
        assert!(matches!(
            publish(&conn, KEDA, "doc-fiche").unwrap(),
            PublishOutcome::NotFound
        ));
        assert!(matches!(
            publish(&conn, KEDA, "doc-lys").unwrap(),
            PublishOutcome::NotFound
        ));
        assert_eq!(published(&conn).1, 6);
    }

    #[test]
    fn publication_trop_lourde() {
        let conn = db();
        let filler = "x".repeat(TEMPLATE_MAX_SIZE);
        document(
            &conn,
            KEDA,
            "doc-lys",
            "template",
            "Lys d'Or",
            lys(json!({ "Notes": filler })),
        );
        assert!(matches!(
            publish(&conn, KEDA, "doc-lys").unwrap(),
            PublishOutcome::TooLarge
        ));
        assert_eq!(published(&conn).1, 6);
    }

    #[test]
    fn etat_des_fiches_et_des_abonnes() {
        let conn = db();
        document(
            &conn,
            KEDA,
            "doc-lys",
            "template",
            "Lys d'Or",
            lys(json!({})),
        );
        document(
            &conn,
            KEDA,
            "s-lucien",
            "sheet",
            "Lucien",
            sheet(json!({ "a0000001": 2 })),
        );
        document(
            &conn,
            KEDA,
            "s-autre",
            "sheet",
            "Autre modèle",
            json!({ "TemplateName": "Givreval" }),
        );
        document(
            &conn,
            ROGER,
            "t-roger",
            "template",
            "Lys d'Or",
            subscription(6),
        );
        document(&conn, ROGER, "s-bram", "sheet", "Bram", sheet(json!({})));
        document(
            &conn,
            ROGER,
            "s-eloise",
            "sheet",
            "Éloïse",
            sheet(json!({ "a0000001": 1 })),
        );
        document(
            &conn,
            IESHA,
            "t-iesha",
            "template",
            "Lys d'Or",
            subscription(4),
        );
        document(
            &conn,
            VEEN,
            "t-veen",
            "template",
            "Lys d'Or",
            subscription(5),
        );
        document(
            &conn,
            VEEN,
            "s-veen",
            "sheet",
            "Sans points",
            json!({ "TemplateName": "Lys d'Or" }),
        );

        let a = audience(&conn, KEDA, "doc-lys").unwrap().unwrap();
        assert_eq!(
            (a.code.as_deref(), a.version, a.subscribers, a.up_to_date),
            (Some("7Y86DH"), Some(6), 3, 1)
        );
        let sheets: Vec<(&str, bool, bool)> = a
            .sheets
            .iter()
            .map(|s| (s.name.as_str(), s.mine, s.distributed))
            .collect();
        assert_eq!(
            sheets,
            vec![
                ("Lucien", true, true),
                ("Bram", false, false),
                ("Éloïse", false, true),
                ("Sans points", false, false)
            ]
        );

        // Un abonné ne voit que ses propres fiches, sans les coffres des autres.
        let copy = audience(&conn, ROGER, "t-roger").unwrap().unwrap();
        assert_eq!(
            (copy.code, copy.subscribers, copy.sheets.len()),
            (None, 0, 2)
        );
        assert!(audience(&conn, ROGER, "doc-lys").unwrap().is_none());
    }
}
