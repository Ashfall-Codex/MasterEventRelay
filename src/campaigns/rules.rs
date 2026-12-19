use std::collections::{HashMap, HashSet};

use rand::Rng;
use serde::Serialize;
use serde_json::{json, Map, Value};

const RULES_VERSION: i64 = 1;
const HEX_CHARS: &[u8] = b"0123456789abcdef";
const VALUE_LIMIT: i64 = 1_000_000;
const DEFAULT_COUNTER_MAX: i64 = 100;
const DEFAULT_COLOR: [(&str, f64); 3] = [("ColorR", 0.8), ("ColorG", 0.5), ("ColorB", 0.2)];
const MAX_ABILITIES: usize = 50;
const ABILITY_FIELDS: [(&str, usize); 3] = [("Name", 64), ("Effect", 2000), ("Uses", 40)];
const MAX_ORIGIN_LENGTH: usize = 64;

// Aucun objet ne porte sur une compétence : leur bonus d'équipement vaut 0, plafond appliqué.
const SKILL_EQUIPMENT_BONUS: i64 = 0;
const EQUIPMENT_KIND: &str = "equipment";

const RULE_LISTS: [&str; 7] = [
    "Attributes",
    "Combat",
    "Skills",
    "Roles",
    "Classes",
    "Ranks",
    "Milestones",
];

fn new_id() -> String {
    let mut rng = rand::thread_rng();
    (0..8)
        .filter_map(|_| HEX_CHARS.get(rng.gen_range(0..HEX_CHARS.len())))
        .map(|&c| c as char)
        .collect()
}

fn int(value: Option<&Value>) -> i64 {
    let Some(Value::Number(n)) = value else {
        return 0;
    };
    n.as_i64()
        .or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
        })
        .unwrap_or(0)
        .clamp(-VALUE_LIMIT, VALUE_LIMIT)
}

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("").trim()
}

fn rows<'a>(
    parent: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = &'a Map<String, Value>> {
    parent
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

fn id_of(row: &Map<String, Value>) -> Option<&str> {
    row.get("Id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

fn identified<'a>(
    parent: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = (&'a str, &'a Map<String, Value>)> {
    rows(parent, key).filter_map(|row| Some((id_of(row)?, row)))
}

struct Attribute {
    id: String,
    name: String,
    base: i64,
}

struct CombatValue {
    id: String,
    name: String,
    base: String,
    cap: i64,
}

struct Skill {
    id: String,
    name: String,
    attribute_id: String,
}

struct Role {
    id: String,
    base_hp: i64,
}

struct Class {
    id: String,
    role_id: String,
    attack_attribute_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rank {
    pub id: String,
    pub name: String,
    pub xp: i64,
    pub abilities: i64,
}

/// Objet du catalogue (`Ashfall.Items` du modèle), réduit à ce qui compte pour les stats.
struct Item {
    id: String,
    equipment: bool,
    bonus_id: String,
    bonus: i64,
}

struct Milestone {
    xp: i64,
    attribute_points: i64,
    skill_points: i64,
}

pub struct Rules {
    attributes: Vec<Attribute>,
    attribute_points: i64,
    hp_attribute: Option<String>,
    combat: Vec<CombatValue>,
    skills: Vec<Skill>,
    skill_points: i64,
    skill_cap: i64,
    roles: Vec<Role>,
    classes: Vec<Class>,
    ranks: Vec<Rank>,
    milestones: Vec<Milestone>,
    xp_counter_id: Option<String>,
    items: Vec<Item>,
}

impl Rules {
    /// `None` quand le modèle n'a pas de règles de progression actives : la fiche reste alors
    /// une fiche simple, dont les stats sont saisies à la main.
    pub fn from_template(template: &Value) -> Option<Rules> {
        let block = template.get("Ashfall")?.as_object()?;
        if block.get("Enabled") == Some(&Value::Bool(false)) {
            return None;
        }

        let mut ranks: Vec<Rank> = identified(block, "Ranks")
            .map(|(id, r)| Rank {
                id: id.to_string(),
                name: text(r.get("Name")).to_string(),
                xp: int(r.get("Xp")),
                abilities: int(r.get("Abilities")),
            })
            .collect();
        ranks.sort_by_key(|r| r.xp);

        Some(Rules {
            attributes: identified(block, "Attributes")
                .map(|(id, a)| Attribute {
                    id: id.to_string(),
                    name: text(a.get("Name")).to_string(),
                    base: int(a.get("Default")),
                })
                .collect(),
            attribute_points: int(block.get("AttributePoints")),
            hp_attribute: block
                .get("Hp")
                .and_then(Value::as_object)
                .map(|hp| text(hp.get("AttributeId")).to_string()),
            combat: identified(block, "Combat")
                .map(|(id, c)| CombatValue {
                    id: id.to_string(),
                    name: text(c.get("Name")).to_string(),
                    base: text(c.get("Base")).to_string(),
                    cap: int(c.get("Cap")),
                })
                .collect(),
            skills: identified(block, "Skills")
                .map(|(id, s)| Skill {
                    id: id.to_string(),
                    name: text(s.get("Name")).to_string(),
                    attribute_id: text(s.get("AttributeId")).to_string(),
                })
                .collect(),
            skill_points: int(block.get("SkillPoints")),
            skill_cap: int(block.get("SkillCap")),
            roles: identified(block, "Roles")
                .map(|(id, r)| Role {
                    id: id.to_string(),
                    base_hp: int(r.get("BaseHp")),
                })
                .collect(),
            classes: identified(block, "Classes")
                .map(|(id, c)| Class {
                    id: id.to_string(),
                    role_id: text(c.get("RoleId")).to_string(),
                    attack_attribute_id: text(c.get("AttackAttributeId")).to_string(),
                })
                .collect(),
            ranks,
            milestones: rows(block, "Milestones")
                .map(|m| Milestone {
                    xp: int(m.get("Xp")),
                    attribute_points: int(m.get("AttributePoints")),
                    skill_points: int(m.get("SkillPoints")),
                })
                .collect(),
            xp_counter_id: Some(text(block.get("XpCounterId")).to_string())
                .filter(|id| !id.is_empty()),
            items: rows(block, "Items")
                .map(|i| Item {
                    id: i
                        .get("Id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    equipment: i.get("Kind").and_then(Value::as_str) == Some(EQUIPMENT_KIND),
                    bonus_id: i
                        .get("BonusId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    bonus: int(i.get("Bonus")).max(0),
                })
                .collect(),
        })
    }

    fn computed_ids(&self) -> HashSet<&str> {
        self.combat
            .iter()
            .map(|c| c.id.as_str())
            .chain(self.skills.iter().map(|s| s.id.as_str()))
            .chain(self.attributes.iter().map(|a| a.id.as_str()))
            .collect()
    }
}

struct Choices {
    class_id: String,
    role_id: String,
    attributes: HashMap<String, i64>,
    skills: HashMap<String, i64>,
    abilities: i64,
    /// `ItemId` des entrées équipées de `Ashfall.Inventory.Items`, une par entrée.
    equipped: Vec<String>,
}

impl Choices {
    fn from_sheet(sheet: &Value) -> Choices {
        let block = sheet.get("Ashfall").and_then(Value::as_object);
        let points = |key: &str| -> HashMap<String, i64> {
            block
                .and_then(|b| b.get(key))
                .and_then(Value::as_object)
                .map(|map| {
                    map.iter()
                        .filter(|(_, v)| v.is_number())
                        .map(|(id, v)| (id.clone(), int(Some(v))))
                        .collect()
                })
                .unwrap_or_default()
        };
        let id = |key: &str| {
            block
                .map(|b| text(b.get(key)).to_string())
                .unwrap_or_default()
        };
        Choices {
            class_id: id("ClassId"),
            role_id: id("RoleId"),
            attributes: points("Attributes"),
            skills: points("Skills"),
            abilities: block.map(|b| rows(b, "Abilities").count()).unwrap_or(0) as i64,
            equipped: block
                .and_then(|b| b.get("Inventory"))
                .and_then(Value::as_object)
                .map(|inv| {
                    rows(inv, "Items")
                        .filter(|e| e.get("Equipped") == Some(&Value::Bool(true)))
                        .filter_map(|e| e.get("ItemId").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Budget {
    pub available: i64,
    pub used: i64,
}

impl Budget {
    fn exceeded(&self) -> bool {
        self.used > self.available
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputedStat {
    pub id: String,
    pub name: String,
    pub modifier: i64,
    pub kind: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Computed {
    pub xp: i64,
    pub rank: Option<Rank>,
    pub next_rank: Option<Rank>,
    pub attribute_points: Budget,
    pub skill_points: Budget,
    pub abilities: Budget,
    pub hp_max: Option<i64>,
    pub stats: Vec<ComputedStat>,
    /// Points placés sur un attribut, une compétence ou une classe que le modèle n'a plus :
    /// ignorés au calcul, jamais effacés de la fiche.
    pub orphans: Vec<String>,
    pub over_budget: bool,
}

impl Computed {
    /// Vrai si un budget déjà dépassé l'est davantage, ou si un budget respecté ne l'est plus.
    pub fn worsens(&self, before: &Computed) -> bool {
        let worse = |now: &Budget, then: &Budget| now.exceeded() && now.used > then.used;
        worse(&self.attribute_points, &before.attribute_points)
            || worse(&self.skill_points, &before.skill_points)
            || worse(&self.abilities, &before.abilities)
    }
}

fn points_spent(map: &HashMap<String, i64>, id: &str) -> i64 {
    map.get(id).copied().unwrap_or(0)
}

fn attribute_total(rules: &Rules, choices: &Choices, id: &str) -> i64 {
    rules
        .attributes
        .iter()
        .find(|a| a.id == id)
        .map(|a| a.base + points_spent(&choices.attributes, id))
        .unwrap_or(0)
}

/// Somme des bonus des objets équipés qui portent sur cette valeur de combat, avant plafond.
/// Même règle que `invBonus` dans le portail Ashfall Connect : une entrée dont l'objet a quitté
/// le catalogue, ou n'est plus un équipement, ne compte pas.
fn equipment_bonus(rules: &Rules, choices: &Choices, combat_id: &str) -> i64 {
    choices
        .equipped
        .iter()
        .filter_map(|item_id| rules.items.iter().find(|i| i.id == *item_id))
        .filter(|i| i.equipment && i.bonus_id == combat_id)
        .map(|i| i.bonus)
        .sum()
}

fn computed_stats(rules: &Rules, choices: &Choices, class: Option<&Class>) -> Vec<ComputedStat> {
    let attribute = |id: &str| attribute_total(rules, choices, id);
    let combat = rules.combat.iter().map(|c| {
        let base = if c.base == "class" {
            class
                .map(|k| attribute(&k.attack_attribute_id))
                .unwrap_or(0)
        } else {
            attribute(&c.base)
        };
        let bonus = equipment_bonus(rules, choices, &c.id).min(c.cap);
        (&c.id, &c.name, base + bonus, "combat")
    });
    let skills = rules.skills.iter().map(|s| {
        let total = attribute(&s.attribute_id)
            + points_spent(&choices.skills, &s.id)
            + SKILL_EQUIPMENT_BONUS.min(rules.skill_cap);
        (&s.id, &s.name, total, "skill")
    });
    let attributes = rules
        .attributes
        .iter()
        .map(|a| (&a.id, &a.name, attribute(&a.id), "attribute"));
    combat
        .chain(skills)
        .chain(attributes)
        .filter(|(_, name, _, _)| !name.is_empty())
        .map(|(id, name, modifier, kind)| ComputedStat {
            id: id.clone(),
            name: name.clone(),
            modifier,
            kind,
        })
        .collect()
}

fn orphans(rules: &Rules, choices: &Choices, class_known: bool) -> Vec<String> {
    let mut orphans: Vec<String> = choices
        .attributes
        .iter()
        .filter(|(id, n)| **n != 0 && !rules.attributes.iter().any(|a| a.id == **id))
        .chain(
            choices
                .skills
                .iter()
                .filter(|(id, n)| **n != 0 && !rules.skills.iter().any(|s| s.id == **id)),
        )
        .map(|(id, _)| id.clone())
        .collect();
    if !choices.class_id.is_empty() && !class_known {
        orphans.push(choices.class_id.clone());
    }
    if !choices.role_id.is_empty() && !rules.roles.iter().any(|r| r.id == choices.role_id) {
        orphans.push(choices.role_id.clone());
    }
    orphans.sort();
    orphans
}

fn point_budgets(rules: &Rules, choices: &Choices, xp: i64) -> (Budget, Budget) {
    let reached = || rules.milestones.iter().filter(|m| m.xp <= xp);
    let attribute_points = Budget {
        available: rules.attribute_points + reached().map(|m| m.attribute_points).sum::<i64>(),
        used: rules
            .attributes
            .iter()
            .map(|a| points_spent(&choices.attributes, &a.id))
            .sum(),
    };
    let skill_points = Budget {
        available: rules.skill_points + reached().map(|m| m.skill_points).sum::<i64>(),
        used: rules
            .skills
            .iter()
            .map(|s| points_spent(&choices.skills, &s.id))
            .sum(),
    };
    (attribute_points, skill_points)
}

/// Le rôle choisi sur la fiche l'emporte ; à défaut, celui de la classe.
fn role<'a>(rules: &'a Rules, choices: &Choices, class: Option<&Class>) -> Option<&'a Role> {
    let find = |id: &str| rules.roles.iter().find(|r| !id.is_empty() && r.id == id);
    find(&choices.role_id).or_else(|| class.and_then(|c| find(&c.role_id)))
}

fn compute(rules: &Rules, choices: &Choices, xp: i64) -> Computed {
    let xp = xp.max(0);
    let class = rules.classes.iter().find(|c| c.id == choices.class_id);
    let role = role(rules, choices, class);
    let rank = rules.ranks.iter().rfind(|r| r.xp <= xp);
    let (attribute_points, skill_points) = point_budgets(rules, choices, xp);
    let abilities = Budget {
        available: rank.map(|r| r.abilities).unwrap_or(0),
        used: choices.abilities,
    };

    Computed {
        xp,
        rank: rank.cloned(),
        next_rank: rules.ranks.iter().find(|r| r.xp > xp).cloned(),
        hp_max: match (&rules.hp_attribute, role) {
            (Some(id), Some(role)) => {
                Some((role.base_hp + attribute_total(rules, choices, id)).max(0))
            }
            _ => None,
        },
        over_budget: attribute_points.exceeded() || skill_points.exceeded() || abilities.exceeded(),
        attribute_points,
        skill_points,
        abilities,
        stats: computed_stats(rules, choices, class),
        orphans: orphans(rules, choices, class.is_some()),
    }
}

pub struct Flattened {
    /// La fiche telle que le plugin la lit : stats, PV max et compteur d'expérience calculés,
    /// lignes alignées sur le modèle courant.
    pub sheet: Value,
    pub computed: Option<Computed>,
}

fn flat_stats(
    template: &Map<String, Value>,
    stored: &Map<String, Value>,
    rules: Option<&Rules>,
    computed: Option<&Computed>,
) -> Vec<Value> {
    let computed_ids = rules.map(Rules::computed_ids).unwrap_or_default();
    let mut stats: Vec<Value> = computed
        .into_iter()
        .flat_map(|c| &c.stats)
        .map(|s| json!({ "Id": s.id, "Name": s.name, "Modifier": s.modifier }))
        .collect();
    for (id, def) in identified(template, "StatDefinitions") {
        let name = text(def.get("Name"));
        if name.is_empty() || computed_ids.contains(id) {
            continue;
        }
        let modifier = identified(stored, "Stats")
            .find(|(stat_id, _)| *stat_id == id)
            .map(|(_, stat)| int(stat.get("Modifier")))
            .unwrap_or_else(|| int(def.get("DefaultValue")));
        stats.push(json!({ "Id": id, "Name": name, "Modifier": modifier }));
    }
    stats
}

fn flat_counters(
    template: &Map<String, Value>,
    stored: &Map<String, Value>,
    xp_counter: Option<&str>,
    computed: Option<&Computed>,
) -> Vec<Value> {
    let mut counters = Vec::new();
    for (id, def) in identified(template, "CounterDefinitions") {
        let name = text(def.get("Name"));
        if name.is_empty() {
            continue;
        }
        let current = identified(stored, "Counters")
            .find(|(counter_id, _)| *counter_id == id)
            .map(|(_, counter)| counter);
        let default_max = match def.get("DefaultMax") {
            Some(Value::Number(_)) => int(def.get("DefaultMax")),
            _ => DEFAULT_COUNTER_MAX,
        };
        let (mut value, mut max) = current
            .map(|c| (int(c.get("Value")), int(c.get("Max"))))
            .unwrap_or((default_max, default_max));
        if let (Some(c), true) = (computed, xp_counter == Some(id)) {
            value = c.xp;
            max =
                c.xp.max(c.next_rank.as_ref().map(|r| r.xp).unwrap_or(c.xp))
                    .max(1);
        }
        let mut row = Map::new();
        row.insert("Id".into(), json!(id));
        row.insert("Name".into(), json!(name));
        row.insert("Value".into(), json!(value));
        row.insert("Max".into(), json!(max));
        for (key, fallback) in DEFAULT_COLOR {
            let color = [def.get(key), current.and_then(|c| c.get(key))]
                .into_iter()
                .flatten()
                .find(|v| v.is_number())
                .cloned()
                .unwrap_or_else(|| json!(fallback));
            row.insert(key.into(), color);
        }
        counters.push(Value::Object(row));
    }
    counters
}

/// Expérience portée par une fiche du coffre : le compteur que le modèle désigne, ou celui qui
/// porte le même nom quand la fiche vient d'une autre copie du modèle. Un compteur d'un autre
/// nom n'est jamais pris pour elle, même s'il a le même identifiant.
pub fn sheet_xp(template: &Value, sheet: &Value) -> i64 {
    let empty = Map::new();
    let Some(id) = Rules::from_template(template).and_then(|r| r.xp_counter_id) else {
        return 0;
    };
    let named = |row: &Map<String, Value>| text(row.get("Name")).trim().to_lowercase();
    let name = identified(template.as_object().unwrap_or(&empty), "CounterDefinitions")
        .find(|(def, _)| *def == id)
        .map(|(_, def)| named(def))
        .unwrap_or_default();
    let counters: Vec<_> = identified(sheet.as_object().unwrap_or(&empty), "Counters").collect();
    counters
        .iter()
        .find(|(c, row)| *c == id && [String::new(), name.clone()].contains(&named(row)))
        .or_else(|| {
            counters
                .iter()
                .find(|(_, row)| !name.is_empty() && named(row) == name)
        })
        .map(|(_, row)| int(row.get("Value")).max(0))
        .unwrap_or(0)
}

pub fn flatten(template: &Value, sheet: &Value, xp: i64) -> Flattened {
    let empty = Map::new();
    let template_fields = template.as_object().unwrap_or(&empty);
    let stored = sheet.as_object().unwrap_or(&empty);
    let rules = Rules::from_template(template);
    let computed = rules
        .as_ref()
        .map(|r| compute(r, &Choices::from_sheet(sheet), xp));
    let xp_counter = rules.as_ref().and_then(|r| r.xp_counter_id.as_deref());
    let mut out = stored.clone();

    let stats = flat_stats(template_fields, stored, rules.as_ref(), computed.as_ref());
    out.insert("Stats".into(), Value::Array(stats));
    let counters = flat_counters(template_fields, stored, xp_counter, computed.as_ref());
    out.insert("Counters".into(), Value::Array(counters));

    if let Some(max) = computed.as_ref().and_then(|c| c.hp_max) {
        let hp = int(stored.get("Hp"));
        let was_full = hp >= int(stored.get("HpMax"));
        out.insert("HpMax".into(), json!(max));
        out.insert("Hp".into(), json!(if was_full { max } else { hp.min(max) }));
    }

    if let Some(name) = template_fields.get("Name").and_then(Value::as_str) {
        out.insert("TemplateName".into(), json!(name));
    }

    Flattened {
        sheet: Value::Object(out),
        computed,
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Rejection {
    pub error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row: Option<usize>,
}

impl Rejection {
    pub fn new(error: &'static str) -> Rejection {
        Rejection {
            error,
            list: None,
            row: None,
        }
    }

    fn at(error: &'static str, list: &'static str, row: usize) -> Rejection {
        Rejection {
            error,
            list: Some(list),
            row: Some(row),
        }
    }
}

fn clean_int(row: &mut Map<String, Value>, key: &str, floor: Option<i64>) {
    let value = int(row.get(key));
    row.insert(key.into(), json!(floor.map_or(value, |f| value.max(f))));
}

fn clean_text(row: &mut Map<String, Value>, key: &str, uppercase: bool) {
    let value = text(row.get(key));
    let value = if uppercase {
        value.to_uppercase()
    } else {
        value.to_string()
    };
    row.insert(key.into(), json!(value));
}

/// Réglages du bloc de règles, bornés. Renvoie vrai si les règles sont actives.
fn clean_rule_settings(block: &mut Map<String, Value>) -> bool {
    let enabled = block.get("Enabled") != Some(&Value::Bool(false));
    block.insert("Enabled".into(), json!(enabled));
    block.insert("Version".into(), json!(RULES_VERSION));
    for key in ["AttributePoints", "SkillPoints", "SkillCap"] {
        clean_int(block, key, Some(0));
    }
    if !matches!(block.get("Hp"), Some(Value::Object(_))) {
        block.insert("Hp".into(), Value::Null);
    }
    if text(block.get("XpCounterId")).is_empty() {
        block.insert("XpCounterId".into(), Value::Null);
    }
    enabled
}

fn clean_rule_row(list: &str, row: &mut Map<String, Value>) {
    match list {
        "Attributes" => {
            clean_text(row, "Name", false);
            clean_text(row, "Abbr", true);
            clean_int(row, "Default", None);
        }
        "Combat" => {
            clean_text(row, "Name", false);
            clean_text(row, "Abbr", true);
            clean_int(row, "Cap", Some(0));
        }
        "Skills" | "Classes" => clean_text(row, "Name", false),
        "Roles" => {
            clean_text(row, "Name", false);
            clean_int(row, "BaseHp", Some(0));
        }
        "Ranks" => {
            clean_text(row, "Name", false);
            clean_int(row, "Xp", Some(0));
            clean_int(row, "Abilities", Some(0));
        }
        _ => {
            clean_int(row, "Xp", Some(0));
            clean_int(row, "AttributePoints", Some(0));
            clean_int(row, "SkillPoints", Some(0));
        }
    }
}

/// Sort une liste du bloc et la rend nettoyée. `seen` porte les identifiants déjà pris, toutes
/// listes confondues.
fn clean_rule_list(
    block: &mut Map<String, Value>,
    list: &'static str,
    enabled: bool,
    seen: &mut HashSet<String>,
) -> Result<Vec<Value>, Rejection> {
    let mut cleaned: Vec<Value> = Vec::new();
    let items = match block.remove(list) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    for item in items {
        let Value::Object(mut row) = item else {
            continue;
        };
        if id_of(&row).is_none() {
            row.insert("Id".into(), json!(new_id()));
        }
        if !seen.insert(id_of(&row).unwrap_or_default().to_string()) {
            return Err(Rejection::at("duplicate_id", list, cleaned.len()));
        }
        clean_rule_row(list, &mut row);
        if enabled && list != "Milestones" {
            if text(row.get("Name")).is_empty() {
                return Err(Rejection::at("missing_name", list, cleaned.len()));
            }
            if list == "Attributes" && text(row.get("Abbr")).is_empty() {
                return Err(Rejection::at("missing_abbreviation", list, cleaned.len()));
            }
        }
        cleaned.push(Value::Object(row));
    }
    if matches!(list, "Ranks" | "Milestones") {
        cleaned.sort_by_key(|row| int(row.get("Xp")));
    }
    if enabled && list == "Ranks" && cleaned.is_empty() {
        return Err(Rejection::new("missing_rank"));
    }
    Ok(cleaned)
}

/// Définitions de stats que les règles imposent : combat, compétences, puis attributs.
fn rule_stat_definitions(block: &Map<String, Value>) -> Vec<Value> {
    let mut definitions = Vec::new();
    for (list, default_key) in [
        ("Combat", None),
        ("Skills", None),
        ("Attributes", Some("Default")),
    ] {
        for (id, row) in identified(block, list) {
            definitions.push(json!({
                "Id": id,
                "Name": text(row.get("Name")),
                "DefaultValue": default_key.map_or(0, |key| int(row.get(key))),
            }));
        }
    }
    definitions
}

/// Met le modèle sous sa forme stockée : lignes identifiées, nombres bornés, rangs et paliers
/// triés, et définitions de stats régénérées depuis les règles. Refuse un modèle dont les
/// règles actives sont incomplètes.
pub fn normalize_template(template: &mut Value) -> Result<(), Rejection> {
    let Some(fields) = template.as_object_mut() else {
        return Err(Rejection::new("invalid_ruleset"));
    };
    if text(fields.get("Name")).is_empty() {
        return Err(Rejection::new("invalid_name"));
    }
    clean_text(fields, "Name", false);

    let Some(Value::Object(block)) = fields.get_mut("Ashfall") else {
        fields.remove("Ashfall");
        return Ok(());
    };

    let enabled = clean_rule_settings(block);
    let mut seen = HashSet::new();
    for list in RULE_LISTS {
        let cleaned = clean_rule_list(block, list, enabled, &mut seen)?;
        block.insert(list.into(), Value::Array(cleaned));
    }

    let mut definitions = if enabled {
        rule_stat_definitions(block)
    } else {
        Vec::new()
    };
    let manual: Vec<Value> = identified(fields, "StatDefinitions")
        .filter(|(id, _)| !seen.contains(*id))
        .map(|(_, def)| Value::Object(def.clone()))
        .collect();
    definitions.extend(manual);
    fields.insert("StatDefinitions".into(), Value::Array(definitions));
    Ok(())
}

/// Met les choix du joueur sous leur forme stockée. Les points placés sur une ligne que le
/// modèle n'a plus sont gardés tels quels : seul le calcul les ignore.
pub fn normalize_sheet(sheet: &mut Value) -> Result<(), Rejection> {
    let Some(fields) = sheet.as_object_mut() else {
        return Err(Rejection::new("invalid_sheet"));
    };
    let Some(Value::Object(block)) = fields.get_mut("Ashfall") else {
        fields.remove("Ashfall");
        return Ok(());
    };

    block.insert("Version".into(), json!(RULES_VERSION));
    for key in ["ClassId", "RoleId"] {
        let id = text(block.get(key)).to_string();
        block.insert(
            key.into(),
            if id.is_empty() {
                Value::Null
            } else {
                json!(id)
            },
        );
    }
    let origin: String = text(block.get("Origin"))
        .chars()
        .take(MAX_ORIGIN_LENGTH)
        .collect();
    block.insert("Origin".into(), json!(origin));

    for key in ["Attributes", "Skills"] {
        let mut kept = Map::new();
        if let Some(Value::Object(points)) = block.remove(key) {
            for (id, value) in points {
                let spent = match value.as_i64() {
                    Some(n) if (0..=VALUE_LIMIT).contains(&n) => n,
                    _ => return Err(Rejection::new("invalid_allocation")),
                };
                if spent > 0 {
                    kept.insert(id, json!(spent));
                }
            }
        }
        block.insert(key.into(), Value::Object(kept));
    }

    let mut abilities = Vec::new();
    for ability in rows(block, "Abilities") {
        if text(ability.get("Name")).is_empty() {
            continue;
        }
        let mut row = Map::new();
        for (key, max) in ABILITY_FIELDS {
            let value: String = text(ability.get(key)).chars().take(max).collect();
            row.insert(key.into(), json!(value));
        }
        abilities.push(Value::Object(row));
    }
    if abilities.len() > MAX_ABILITIES {
        return Err(Rejection::new("too_many_abilities"));
    }
    block.insert("Abilities".into(), Value::Array(abilities));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lys_dor() -> Value {
        json!({
            "Name": "Lys d'Or",
            "StatDefinitions": [{ "Id": "m0000001", "Name": "Chance", "DefaultValue": 2 }],
            "CounterDefinitions": [
                { "Id": "k0000001", "Name": "Expérience", "DefaultMax": 100, "ColorR": 0.1, "ColorG": 0.2, "ColorB": 0.3 },
                { "Id": "k0000002", "Name": "Destin", "DefaultMax": 3 },
            ],
            "Ashfall": {
                "Enabled": true,
                "Attributes": [
                    { "Id": "a0000001", "Name": "Force", "Abbr": "for", "Default": 0 },
                    { "Id": "a0000002", "Name": "Dextérité", "Abbr": "DEX", "Default": 0 },
                    { "Id": "a0000003", "Name": "Vitalité", "Abbr": "VIT", "Default": 0 },
                ],
                "AttributePoints": 8,
                "Hp": { "AttributeId": "a0000003", "Cap": 2 },
                "Combat": [
                    { "Id": "c0000001", "Name": "Attaque", "Abbr": "ATT", "Base": "class", "Cap": 2 },
                    { "Id": "c0000002", "Name": "Défense", "Abbr": "DEF", "Base": "a0000003", "Cap": 2 },
                ],
                "Skills": [{ "Id": "s0000001", "Name": "Discrétion", "AttributeId": "a0000002" }],
                "SkillPoints": 17,
                "SkillCap": 2,
                "Roles": [
                    { "Id": "r0000001", "Name": "Combattant corps-à-corps", "BaseHp": 7 },
                    { "Id": "r0000002", "Name": "Protecteur", "BaseHp": 9 },
                ],
                "Classes": [{ "Id": "l0000001", "Name": "Surineur / Ninja", "RoleId": "r0000001", "AttackAttributeId": "a0000002" }],
                "Ranks": [
                    { "Id": "g0000004", "Name": "Élite", "Xp": 60, "Abilities": 3 },
                    { "Id": "g0000001", "Name": "Recrue", "Xp": 0, "Abilities": 0 },
                    { "Id": "g0000005", "Name": "Champion", "Xp": 120, "Abilities": 5 },
                ],
                "Milestones": [{ "Id": "p0000001", "Xp": 30, "AttributePoints": 1, "SkillPoints": 2 }],
                "XpCounterId": "k0000001",
            },
        })
    }

    fn eloise() -> Value {
        json!({
            "Name": "Éloïse",
            "Hp": 100,
            "HpMax": 100,
            "Mp": 0,
            "MpMax": 0,
            "Stats": [{ "Id": "m0000001", "Name": "Chance", "Modifier": 5 }, { "Id": "zzzzzzzz", "Name": "Retirée", "Modifier": 9 }],
            "Counters": [{ "Id": "k0000001", "Name": "Expérience", "Value": 999, "Max": 999 }],
            "Ashfall": {
                "ClassId": "l0000001",
                "Attributes": { "a0000002": 4, "a0000003": 1 },
                "Skills": { "s0000001": 5 },
                "Abilities": [{ "Name": "Pas de l'ombre", "Effect": "", "Uses": "1× par combat" }],
            },
        })
    }

    fn stat(flat: &Flattened, name: &str) -> i64 {
        flat.sheet["Stats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["Name"] == name)
            .unwrap_or_else(|| panic!("stat absente : {name}"))["Modifier"]
            .as_i64()
            .unwrap()
    }

    #[test]
    fn fiche_de_reference() {
        let flat = flatten(&lys_dor(), &eloise(), 60);
        let computed = flat.computed.as_ref().unwrap();
        assert_eq!(stat(&flat, "Attaque"), 4);
        assert_eq!(stat(&flat, "Défense"), 1);
        assert_eq!(stat(&flat, "Discrétion"), 9);
        assert_eq!(stat(&flat, "Chance"), 5);
        assert_eq!(flat.sheet["HpMax"], 8);
        assert_eq!(flat.sheet["Hp"], 8);
        assert_eq!(computed.rank.as_ref().unwrap().name, "Élite");
        assert_eq!(computed.next_rank.as_ref().unwrap().name, "Champion");
        assert_eq!(
            computed.attribute_points,
            Budget {
                available: 9,
                used: 5
            }
        );
        assert_eq!(
            computed.skill_points,
            Budget {
                available: 19,
                used: 5
            }
        );
        assert_eq!(
            computed.abilities,
            Budget {
                available: 3,
                used: 1
            }
        );
        assert!(!computed.over_budget);
        assert!(computed.orphans.is_empty());
        assert_eq!(flat.sheet["TemplateName"], "Lys d'Or");
    }

    #[test]
    fn stats_dans_l_ordre_du_modele_sans_les_lignes_retirees() {
        let flat = flatten(&lys_dor(), &eloise(), 0);
        let names: Vec<&str> = flat.sheet["Stats"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["Name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "Attaque",
                "Défense",
                "Discrétion",
                "Force",
                "Dextérité",
                "Vitalité",
                "Chance"
            ]
        );
    }

    #[test]
    fn compteur_d_experience_et_compteurs_alignes() {
        let flat = flatten(&lys_dor(), &eloise(), 75);
        let counters = flat.sheet["Counters"].as_array().unwrap();
        assert_eq!(counters.len(), 2);
        assert_eq!(counters[0]["Value"], 75);
        assert_eq!(counters[0]["Max"], 120);
        assert_eq!(counters[0]["ColorR"], 0.1);
        assert_eq!(counters[1]["Name"], "Destin");
        assert_eq!(counters[1]["Value"], 3);
        assert_eq!(counters[1]["Max"], 3);
        assert_eq!(counters[1]["ColorR"], 0.8);

        let last = flatten(&lys_dor(), &eloise(), 500);
        assert_eq!(last.sheet["Counters"][0]["Max"], 500);
        let zero = flatten(&lys_dor(), &json!({}), 0);
        assert_eq!(zero.sheet["Counters"][0]["Max"], 60);
    }

    #[test]
    fn paliers_atteints_au_seuil_exact() {
        let below = flatten(&lys_dor(), &eloise(), 29).computed.unwrap();
        let at = flatten(&lys_dor(), &eloise(), 30).computed.unwrap();
        assert_eq!(below.attribute_points.available, 8);
        assert_eq!(at.attribute_points.available, 9);
        assert_eq!(at.skill_points.available, 19);
        assert_eq!(below.rank.unwrap().name, "Recrue");
        assert_eq!(
            flatten(&lys_dor(), &eloise(), 59)
                .computed
                .unwrap()
                .rank
                .unwrap()
                .name,
            "Recrue"
        );
    }

    #[test]
    fn sans_classe_le_pv_max_de_la_fiche_est_garde() {
        let mut sheet = eloise();
        sheet["Ashfall"]["ClassId"] = Value::Null;
        sheet["Hp"] = json!(40);
        let flat = flatten(&lys_dor(), &sheet, 0);
        assert_eq!(flat.computed.as_ref().unwrap().hp_max, None);
        assert_eq!(flat.sheet["HpMax"], 100);
        assert_eq!(flat.sheet["Hp"], 40);
        assert_eq!(stat(&flat, "Attaque"), 0);
    }

    #[test]
    fn role_de_la_fiche_prioritaire_sur_celui_de_la_classe() {
        let mut sheet = eloise();
        sheet["Ashfall"]["RoleId"] = json!("r0000002");
        let flat = flatten(&lys_dor(), &sheet, 0);
        assert_eq!(flat.sheet["HpMax"], 10);
        assert!(flat.computed.as_ref().unwrap().orphans.is_empty());

        sheet["Ashfall"]["ClassId"] = Value::Null;
        let flat = flatten(&lys_dor(), &sheet, 0);
        assert_eq!(flat.sheet["HpMax"], 10);
        assert_eq!(stat(&flat, "Attaque"), 0);

        let mut sheet = eloise();
        sheet["Ashfall"]["RoleId"] = json!("disparu4");
        let flat = flatten(&lys_dor(), &sheet, 0);
        assert_eq!(flat.sheet["HpMax"], 8);
        assert_eq!(flat.computed.unwrap().orphans, ["disparu4"]);

        let mut template = lys_dor();
        template["Ashfall"]["Classes"][0]["RoleId"] = json!("");
        let computed = flatten(&template, &eloise(), 0).computed.unwrap();
        assert_eq!(computed.hp_max, None);
    }

    #[test]
    fn pv_entames_bornes_au_nouveau_maximum() {
        let mut sheet = eloise();
        sheet["Hp"] = json!(5);
        assert_eq!(flatten(&lys_dor(), &sheet, 0).sheet["Hp"], 5);
        sheet["Hp"] = json!(50);
        assert_eq!(flatten(&lys_dor(), &sheet, 0).sheet["Hp"], 8);
    }

    #[test]
    fn points_orphelins_ignores_et_signales() {
        let mut sheet = eloise();
        sheet["Ashfall"]["Attributes"]["disparu1"] = json!(6);
        sheet["Ashfall"]["Skills"]["disparu2"] = json!(3);
        sheet["Ashfall"]["ClassId"] = json!("disparu3");
        let computed = flatten(&lys_dor(), &sheet, 0).computed.unwrap();
        assert_eq!(computed.attribute_points.used, 5);
        assert_eq!(computed.skill_points.used, 5);
        assert_eq!(computed.orphans, ["disparu1", "disparu2", "disparu3"]);
    }

    #[test]
    fn depassement_signale_et_aggravation_detectee() {
        let at = |force: i64| {
            let mut sheet = eloise();
            sheet["Ashfall"]["Attributes"]["a0000001"] = json!(force);
            flatten(&lys_dor(), &sheet, 60).computed.unwrap()
        };
        let before = at(0);
        assert!(!before.over_budget);
        assert!(!at(4).over_budget);

        let over = at(5);
        assert!(over.over_budget);
        assert!(over.worsens(&before));

        let nearer = at(6);
        assert!(nearer.over_budget);
        assert!(!nearer.worsens(&at(10)));
        assert!(!nearer.worsens(&nearer));

        let recruit = flatten(&lys_dor(), &eloise(), 0).computed.unwrap();
        assert_eq!(
            recruit.abilities,
            Budget {
                available: 0,
                used: 1
            }
        );
        assert!(recruit.over_budget);
    }

    #[test]
    fn regles_desactivees_ou_absentes() {
        let mut template = lys_dor();
        template["Ashfall"]["Enabled"] = json!(false);
        let flat = flatten(&template, &eloise(), 60);
        assert!(flat.computed.is_none());
        assert_eq!(flat.sheet["HpMax"], 100);
        assert_eq!(flat.sheet["Counters"][0]["Value"], 999);
        let names: Vec<&str> = flat.sheet["Stats"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["Name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Chance"]);
    }

    #[test]
    fn modele_normalise() {
        let mut template = lys_dor();
        template["Ashfall"]["Skills"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "Name": "  Acrobaties ", "AttributeId": "a0000002" }));
        template["StatDefinitions"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "Id": "c0000001", "Name": "Attaque", "DefaultValue": 0 }));
        normalize_template(&mut template).unwrap();

        let rules = &template["Ashfall"];
        assert_eq!(rules["Attributes"][0]["Abbr"], "FOR");
        let ranks: Vec<&str> = rules["Ranks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["Name"].as_str().unwrap())
            .collect();
        assert_eq!(ranks, ["Recrue", "Élite", "Champion"]);
        let added = &rules["Skills"][1];
        assert_eq!(added["Name"], "Acrobaties");
        assert_eq!(added["Id"].as_str().unwrap().len(), 8);

        let names: Vec<&str> = template["StatDefinitions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["Name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "Attaque",
                "Défense",
                "Discrétion",
                "Acrobaties",
                "Force",
                "Dextérité",
                "Vitalité",
                "Chance"
            ]
        );

        let mut again = template.clone();
        normalize_template(&mut again).unwrap();
        assert_eq!(again, template);
    }

    #[test]
    fn modele_incomplet_refuse() {
        let mut unnamed = lys_dor();
        unnamed["Ashfall"]["Combat"][1]["Name"] = json!("  ");
        assert_eq!(
            normalize_template(&mut unnamed),
            Err(Rejection::at("missing_name", "Combat", 1))
        );

        let mut no_rank = lys_dor();
        no_rank["Ashfall"]["Ranks"] = json!([]);
        assert_eq!(
            normalize_template(&mut no_rank),
            Err(Rejection::new("missing_rank"))
        );

        let mut twice = lys_dor();
        twice["Ashfall"]["Skills"][0]["Id"] = json!("a0000001");
        assert_eq!(
            normalize_template(&mut twice),
            Err(Rejection::at("duplicate_id", "Skills", 0))
        );

        let mut disabled = lys_dor();
        disabled["Ashfall"]["Enabled"] = json!(false);
        disabled["Ashfall"]["Ranks"] = json!([]);
        normalize_template(&mut disabled).unwrap();
        assert_eq!(disabled["StatDefinitions"].as_array().unwrap().len(), 1);

        assert_eq!(
            normalize_template(&mut json!([])),
            Err(Rejection::new("invalid_ruleset"))
        );
        assert_eq!(
            normalize_template(&mut json!({})),
            Err(Rejection::new("invalid_name"))
        );
    }

    #[test]
    fn choix_normalises() {
        let mut sheet = eloise();
        sheet["Ashfall"]["Attributes"]["a0000001"] = json!(0);
        sheet["Ashfall"]["Attributes"]["disparu1"] = json!(2);
        sheet["Ashfall"]["Abilities"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "Name": " ", "Effect": "sans nom" }));
        sheet["Ashfall"]["RoleId"] = json!("");
        normalize_sheet(&mut sheet).unwrap();
        let block = &sheet["Ashfall"];
        assert_eq!(block["RoleId"], Value::Null);
        assert_eq!(block["ClassId"], "l0000001");
        assert!(block["Attributes"].get("a0000001").is_none());
        assert_eq!(block["Attributes"]["disparu1"], 2);
        assert_eq!(block["Abilities"].as_array().unwrap().len(), 1);
        assert_eq!(block["Abilities"][0]["Effect"], "");

        let effect = format!("Condition : 16+ naturel.\n\n- {}", "é".repeat(2100));
        let mut sheet = eloise();
        sheet["Ashfall"]["Abilities"][0]["Effect"] = json!(effect);
        normalize_sheet(&mut sheet).unwrap();
        let kept = sheet["Ashfall"]["Abilities"][0]["Effect"].as_str().unwrap();
        assert_eq!(kept.chars().count(), 2000);
        assert!(kept.starts_with("Condition : 16+ naturel.\n\n- é"));

        for bad in [json!(-1), json!(1.5), json!("3"), json!(VALUE_LIMIT + 1)] {
            let mut sheet = eloise();
            sheet["Ashfall"]["Skills"]["s0000001"] = bad;
            assert_eq!(
                normalize_sheet(&mut sheet),
                Err(Rejection::new("invalid_allocation"))
            );
        }
    }

    fn golden() -> Value {
        serde_json::from_str(include_str!("golden.json")).unwrap()
    }

    #[test]
    fn calcul_identique_a_celui_du_portail() {
        let golden = golden();
        let rulesets = golden["rulesets"].as_array().unwrap();
        let mut runs = 0;
        for case in golden["cases"].as_array().unwrap() {
            let template = &rulesets[case["ruleset"].as_u64().unwrap() as usize];
            for run in case["runs"].as_array().unwrap() {
                let xp = run["xp"].as_i64().unwrap();
                let expected = &run["expected"];
                let context = format!("{}, fiche {}, {} XP", template["Name"], case["sheet"], xp);
                let flat = flatten(template, &case["sheet"], xp);
                let Some(c) = &flat.computed else {
                    assert!(expected.is_null(), "{context}");
                    continue;
                };
                let stats: Vec<Value> = c.stats.iter().map(|s| json!([s.id, s.modifier])).collect();
                let pair = |b: &Budget| json!([b.used, b.available]);
                assert_eq!(json!(stats), expected["stats"], "{context}");
                assert_eq!(json!(c.xp), expected["xp"], "{context}");
                assert_eq!(json!(c.hp_max), expected["hpMax"], "{context}");
                assert_eq!(
                    json!(c.rank.as_ref().map(|r| &r.id)),
                    expected["rank"],
                    "{context}"
                );
                assert_eq!(
                    json!(c.next_rank.as_ref().map(|r| &r.id)),
                    expected["nextRank"],
                    "{context}"
                );
                assert_eq!(
                    pair(&c.attribute_points),
                    expected["attributes"],
                    "{context}"
                );
                assert_eq!(pair(&c.skill_points), expected["skills"], "{context}");
                assert_eq!(pair(&c.abilities), expected["abilities"], "{context}");
                assert_eq!(
                    flat.sheet["Counters"][0]["Max"], expected["xpMax"],
                    "{context}"
                );
                runs += 1;
            }
        }
        assert!(runs > 200, "{runs} calculs comparés seulement");
    }

    #[test]
    fn normalisation_identique_a_celle_du_portail() {
        let golden = golden();
        let entries = golden["normalized"].as_array().unwrap();
        assert!(entries.len() >= 5);
        for entry in entries {
            let mut template = json!({ "Name": "Modèle", "Ashfall": entry["raw"] });
            normalize_template(&mut template).unwrap();
            assert_eq!(template["Ashfall"], entry["rules"]);
            assert_eq!(template["StatDefinitions"], entry["definitions"]);
        }
    }

    fn armurerie() -> Value {
        let mut template = lys_dor();
        template["Ashfall"]["Items"] = json!([
            { "Id": "i0000001", "Name": "Bouclier", "Kind": "equipment", "Slot": "off", "BonusId": "c0000002", "Bonus": 1 },
            { "Id": "i0000002", "Name": "Dague", "Kind": "equipment", "Slot": "main", "BonusId": "c0000001", "Bonus": 2 },
            { "Id": "i0000003", "Name": "Anneau", "Kind": "equipment", "Slot": "ring", "BonusId": "c0000001", "Bonus": 1 },
            { "Id": "i0000004", "Name": "Potion", "Kind": "combat", "BonusId": "c0000001", "Bonus": 2 },
        ]);
        template
    }

    fn equipe(entries: &[(&str, bool)]) -> Value {
        let mut sheet = eloise();
        let items: Vec<Value> = entries
            .iter()
            .enumerate()
            .map(|(n, (item, on))| json!({ "Uid": format!("u{n}"), "ItemId": item, "Qty": 1, "Equipped": on }))
            .collect();
        sheet["Ashfall"]["Inventory"] = json!({ "Items": items, "Log": [] });
        sheet
    }

    #[test]
    fn bonus_d_equipement_sous_le_plafond() {
        let flat = flatten(&armurerie(), &equipe(&[("i0000001", true)]), 0);
        assert_eq!(stat(&flat, "Défense"), 2);
        assert_eq!(stat(&flat, "Attaque"), 4);
        assert_eq!(stat(&flat, "Discrétion"), 9);
        assert_eq!(stat(&flat, "Vitalité"), 1);
    }

    #[test]
    fn bonus_d_equipement_plafonne() {
        let flat = flatten(
            &armurerie(),
            &equipe(&[("i0000002", true), ("i0000003", true)]),
            0,
        );
        assert_eq!(stat(&flat, "Attaque"), 6);
        assert_eq!(stat(&flat, "Défense"), 1);

        let mut sans_plafond = armurerie();
        sans_plafond["Ashfall"]["Combat"][0]["Cap"] = json!(5);
        let flat = flatten(
            &sans_plafond,
            &equipe(&[("i0000002", true), ("i0000003", true)]),
            0,
        );
        assert_eq!(stat(&flat, "Attaque"), 7);
    }

    #[test]
    fn objet_non_equipe_sans_bonus() {
        let mut sheet = equipe(&[("i0000001", false), ("i0000002", false)]);
        sheet["Ashfall"]["Inventory"]["Items"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "Uid": "u9", "ItemId": "i0000003", "Qty": 1 }));
        let flat = flatten(&armurerie(), &sheet, 0);
        assert_eq!(stat(&flat, "Attaque"), 4);
        assert_eq!(stat(&flat, "Défense"), 1);
    }

    #[test]
    fn objet_retire_du_catalogue_ou_hors_equipement_sans_bonus() {
        let sheet = equipe(&[("i0000001", true), ("i0000002", true), ("i0000004", true)]);
        let mut template = armurerie();
        template["Ashfall"]["Items"]
            .as_array_mut()
            .unwrap()
            .retain(|i| i["Id"] != "i0000001");
        let flat = flatten(&template, &sheet, 0);
        assert_eq!(stat(&flat, "Défense"), 1);
        assert_eq!(stat(&flat, "Attaque"), 6);

        let flat = flatten(&lys_dor(), &sheet, 0);
        assert_eq!(stat(&flat, "Défense"), 1);
        assert_eq!(stat(&flat, "Attaque"), 4);

        let flat = flatten(&armurerie(), &equipe(&[("i0000004", true)]), 0);
        assert_eq!(stat(&flat, "Attaque"), 4);
    }
}
