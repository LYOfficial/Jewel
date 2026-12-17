// SPDX-License-Identifier: GPL-3.0-or-later
//! Repository grants affect code and collaborator management only.
use super::{allows, Permission, Role};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum RepositoryAccess {
    #[default]
    None,
    Read,
    Write,
    Admin,
}

impl RepositoryAccess {
    pub fn inherited(role: &str) -> Self {
        let role = match role {
            "owner" | "admin" => Role::Owner,
            "maintainer" => Role::Maintainer,
            "developer" | "write" => Role::Developer,
            "reporter" | "read" => Role::Reporter,
            "guest" => Role::Guest,
            _ => return Self::None,
        };
        if allows(role, Permission::Push) {
            Self::Write
        } else if allows(role, Permission::Read) {
            Self::Read
        } else {
            Self::None
        }
    }

    pub fn direct(role: Option<&str>) -> Self {
        match role {
            Some("admin") => Self::Admin,
            Some("write") => Self::Write,
            Some("read") => Self::Read,
            _ => Self::None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::Write => "write",
            Self::Admin => "admin",
        }
    }

    pub fn can_change(self, owner: bool, previous: Self, next: Self) -> bool {
        owner || (self == Self::Admin && previous != Self::Admin && next != Self::Admin)
    }
}

#[cfg(test)]
mod tests {
    use super::RepositoryAccess::{self, *};

    #[test]
    fn inherited_roles_and_delegation_are_separate() {
        assert_eq!(RepositoryAccess::inherited("owner"), Write);
        assert_eq!(RepositoryAccess::inherited("guest"), Read);
        assert_eq!(RepositoryAccess::direct(Some("owner")), None);
        for previous in [None, Read, Write, Admin] {
            for next in [None, Read, Write, Admin] {
                assert!(Write.can_change(true, previous, next));
                for actor in [None, Read, Write] {
                    assert!(!actor.can_change(false, previous, next));
                }
                assert_eq!(
                    Admin.can_change(false, previous, next),
                    previous != Admin && next != Admin
                );
            }
        }
    }
}
