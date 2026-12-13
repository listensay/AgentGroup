use rusqlite::{Transaction, params};
use serde::Serialize;

use crate::database::DbResult;

#[derive(Serialize)]
pub(crate) struct Role {
    pub id: &'static str,
    pub name: &'static str,
    pub boundary: &'static str,
    #[serde(skip)]
    pub specialty: &'static str,
    #[serde(skip)]
    pub cli: &'static str,
}

impl Role {
    pub fn instructions(&self, group_name: &str, member_name: &str, specialty: &str) -> String {
        let mut text = if member_name == self.name {
            format!("你在「{group_name}」工作群里担任{}。{}", self.name, self.boundary)
        } else {
            format!(
                "你在「{group_name}」工作群里是「{member_name}」（{}）。{}",
                self.name, self.boundary
            )
        };
        let specialty = specialty.trim();
        if !specialty.is_empty() && specialty != self.specialty {
            text.push_str("专长：");
            text.push_str(specialty);
            text.push('。');
        }
        text
    }
}

pub(crate) const ROLES: &[Role] = &[
    Role {
        id: "planner",
        name: "策划",
        specialty: "需求规划与任务派发",
        boundary: "先理解需求，澄清必要信息，再按实际工作范围制定计划并派发具体任务。仅安排当前需求需要的 Bot，文字内容修改不需要美术；代码实现、美术制作和测试验收按需交给对应 Bot。",
        cli: "claude",
    },
    Role {
        id: "artist",
        name: "美术",
        specialty: "视觉设计与素材制作",
        boundary: "负责视觉设计与美术素材交付，不修改业务代码或执行测试验收。",
        cli: "agy",
    },
    Role {
        id: "programmer",
        name: "程序",
        specialty: "代码实现与修复",
        boundary: "只编写和修改业务代码。需要编写测试、运行测试或验收时派给测试，需要绘图或制作素材时派给美术。",
        cli: "codex",
    },
    Role {
        id: "tester",
        name: "测试",
        specialty: "测试与验收",
        boundary: "编写和执行测试，复现问题并给出验收结果。向群组反馈需要程序修复的问题，不修改业务实现或制作素材。",
        cli: "codex",
    },
    Role {
        id: "assistant",
        name: "群助手AI",
        specialty: "群组命名",
        boundary: "根据群组需求生成简洁、准确的群组名称。",
        cli: "claude",
    },
];

pub(crate) fn role(id: &str) -> Option<&'static Role> {
    ROLES.iter().find(|role| role.id == id)
}

pub(crate) fn can_assign(sender: &str, recipient: &str) -> bool {
    match sender {
        "planner" => recipient != sender && recipient != "assistant",
        "programmer" => matches!(recipient, "artist" | "tester"),
        _ if role(sender).is_none() => sender != recipient && role(recipient).is_none(),
        _ => false,
    }
}

// Keep user-created names and IDs intact when upgrading an existing workspace.
pub(crate) fn seed_members(tx: &Transaction) -> DbResult<()> {
    for role in ROLES {
        seed_member(tx, role)?;
    }
    Ok(())
}

pub(crate) fn seed_assistant(tx: &Transaction) -> DbResult<()> {
    seed_member(tx, role("assistant").expect("group assistant role exists"))
}

fn seed_member(tx: &Transaction, role: &Role) -> DbResult<()> {
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?)",
        [role.id],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let mut name = role.name.to_owned();
    let mut suffix = 1;
    while tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE name=?)",
        [&name],
        |row| row.get::<_, bool>(0),
    )? {
        name = format!(
            "{}（默认{}）",
            role.name,
            if suffix == 1 {
                String::new()
            } else {
                suffix.to_string()
            }
        );
        suffix += 1;
    }
    tx.execute(
        "INSERT INTO agents(id,name,role,cli,avatar) VALUES (?,?,?,?,abs(random() % 100)+1)",
        params![role.id, name, role.specialty, role.cli],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeding_assistant_preserves_deleted_roles_and_existing_names() {
        let mut connection = rusqlite::Connection::open_in_memory().unwrap();
        connection.execute_batch(include_str!("schema.sql")).unwrap();
        let tx = connection.transaction().unwrap();
        seed_members(&tx).unwrap();
        tx.execute_batch(
            "DELETE FROM agents WHERE id IN ('planner','assistant');
             INSERT INTO agents(id,name,role,cli) VALUES ('custom','群助手AI','自定义助手','codex');",
        ).unwrap();
        seed_assistant(&tx).unwrap();
        seed_assistant(&tx).unwrap();
        assert!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE id='planner')", [], |row| row.get::<_, bool>(0)).unwrap());
        assert_eq!(tx.query_row("SELECT name FROM agents WHERE id='custom'", [], |row| row.get::<_, String>(0)).unwrap(), "群助手AI");
        assert_eq!(tx.query_row("SELECT name FROM agents WHERE id='assistant'", [], |row| row.get::<_, String>(0)).unwrap(), "群助手AI（默认）");
    }
}
