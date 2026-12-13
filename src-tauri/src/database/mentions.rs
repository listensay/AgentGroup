use rusqlite::Transaction;

use super::{DbResult, collect_rows, workspace::group_members};

pub(crate) fn mentions<'a>(
    text: &str,
    members: &'a [(String, String)],
) -> Vec<(std::ops::Range<usize>, &'a str)> {
    let mut matches = Vec::new();
    let mut end = 0;
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    for (at, _) in text.match_indices('@') {
        if at < end
            || text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c == '@' || is_word(c))
        {
            continue;
        }
        let start = at + 1;
        let rest = &text[start..];
        let found = members
            .iter()
            .filter_map(|(id, name)| {
                let length = rest
                    .char_indices()
                    .nth(name.chars().count())
                    .map_or(rest.len(), |(offset, _)| offset);
                let (candidate, after) = rest.split_at(length);
                (candidate.to_lowercase() == name.to_lowercase()
                    && !after.chars().next().is_some_and(is_word))
                .then_some((length, id.as_str()))
            })
            .max_by_key(|(length, _)| *length);
        if let Some((length, id)) = found {
            end = start + length;
            matches.push((start..end, id));
        }
    }
    matches
}

pub(super) fn rewrite_draft_mentions(
    tx: &Transaction<'_>,
    id: &str,
    new_name: &str,
) -> DbResult<()> {
    let drafts = collect_rows(
        tx,
        "SELECT g.id,draft FROM chat_groups g JOIN group_members m ON g.id=m.group_id WHERE m.agent_id=? AND draft LIKE '%@%'",
        [id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )?;
    for (group, mut draft) in drafts {
        let members = group_members(tx, &group)?;
        for (range, target) in mentions(&draft, &members).into_iter().rev() {
            if target == id {
                draft.replace_range(range, new_name);
            }
        }
        tx.execute("UPDATE chat_groups SET draft=? WHERE id=?", (draft, group))?;
    }
    Ok(())
}
