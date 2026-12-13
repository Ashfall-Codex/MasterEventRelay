use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Player,
    Gm,
    Owner,
}

impl Role {
    pub fn from_db(value: i64) -> Option<Role> {
        match value {
            0 => Some(Role::Player),
            1 => Some(Role::Gm),
            2 => Some(Role::Owner),
            _ => None,
        }
    }

    pub fn to_db(self) -> i64 {
        self as i64
    }

    pub fn parse(value: &str) -> Option<Role> {
        match value {
            "player" => Some(Role::Player),
            "gm" => Some(Role::Gm),
            "owner" => Some(Role::Owner),
            _ => None,
        }
    }

    pub fn leads(self) -> bool {
        self >= Role::Gm
    }
}

/// Identifiant d'un compte Ashfall tel que Connect le transmet, ramené en minuscules.
pub fn account_id(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let well_formed = raw.len() == 36
        && raw.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    well_formed.then(|| raw.to_ascii_lowercase())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    View,
    EditCampaign,
    Archive,
    EditRuleset,
    Invite(Role),
    SetRole,
    RemoveMember { own: bool },
    CreateSheet,
    ReadSheet { own: bool },
    WriteSheet { own: bool },
    DeleteSheet { own: bool },
    GrantXp,
}

/// Seule règle de droits des campagnes : chaque route passe par ici, avec le rôle du membre.
/// Un compte qui n'est pas membre n'arrive jamais jusqu'à cette fonction.
pub fn allows(role: Role, action: Action) -> bool {
    match action {
        Action::View | Action::CreateSheet => true,
        Action::EditCampaign | Action::Archive | Action::SetRole => role == Role::Owner,
        Action::EditRuleset | Action::GrantXp => role.leads(),
        Action::Invite(granted) => match granted {
            Role::Player => role.leads(),
            Role::Gm => role == Role::Owner,
            Role::Owner => false,
        },
        Action::RemoveMember { own } => own || role == Role::Owner,
        Action::ReadSheet { own } | Action::WriteSheet { own } | Action::DeleteSheet { own } => {
            own || role.leads()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROLES: [Role; 3] = [Role::Player, Role::Gm, Role::Owner];

    fn allowed(action: Action) -> Vec<Role> {
        ROLES.into_iter().filter(|r| allows(*r, action)).collect()
    }

    #[test]
    fn table_des_droits() {
        let everyone = ROLES.to_vec();
        let leaders = vec![Role::Gm, Role::Owner];
        let owner = vec![Role::Owner];

        assert_eq!(allowed(Action::View), everyone);
        assert_eq!(allowed(Action::CreateSheet), everyone);
        assert_eq!(allowed(Action::EditCampaign), owner);
        assert_eq!(allowed(Action::Archive), owner);
        assert_eq!(allowed(Action::SetRole), owner);
        assert_eq!(allowed(Action::EditRuleset), leaders);
        assert_eq!(allowed(Action::GrantXp), leaders);
        assert_eq!(allowed(Action::Invite(Role::Player)), leaders);
        assert_eq!(allowed(Action::Invite(Role::Gm)), owner);
        assert_eq!(allowed(Action::Invite(Role::Owner)), Vec::<Role>::new());
        assert_eq!(allowed(Action::RemoveMember { own: true }), everyone);
        assert_eq!(allowed(Action::RemoveMember { own: false }), owner);

        for (own, other) in [
            (
                Action::ReadSheet { own: true },
                Action::ReadSheet { own: false },
            ),
            (
                Action::WriteSheet { own: true },
                Action::WriteSheet { own: false },
            ),
            (
                Action::DeleteSheet { own: true },
                Action::DeleteSheet { own: false },
            ),
        ] {
            assert_eq!(allowed(own), everyone);
            assert_eq!(allowed(other), leaders);
        }
    }

    #[test]
    fn identifiant_de_compte() {
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
        assert_eq!(account_id(id).as_deref(), Some(id));
        assert_eq!(
            account_id(&format!(" {} ", id.to_uppercase())).as_deref(),
            Some(id)
        );
        for wrong in [
            "",
            "ME-ABCD2345",
            "3f2504e04f8941d39a0c0305e82c3301",
            &id[1..],
            "3f2504e0-4f89-41d3-9a0c-0305e82c330g",
        ] {
            assert_eq!(account_id(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn roles_stockes_et_transmis() {
        for role in ROLES {
            assert_eq!(Role::from_db(role.to_db()), Some(role));
        }
        assert_eq!(Role::from_db(3), None);
        assert_eq!(Role::parse("gm"), Some(Role::Gm));
        assert_eq!(Role::parse("GM"), None);
        assert_eq!(serde_json::to_value(Role::Owner).unwrap(), "owner");
        assert!(Role::Owner > Role::Gm && Role::Gm > Role::Player);
    }
}
