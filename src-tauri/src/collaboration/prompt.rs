use std::fmt::Write;

use super::{CollaborationContext, status_label, truncate_chars};

pub(crate) fn build_prompt_section(
    ctx: &CollaborationContext,
    prior_lines: &[String],
    handoff_lines: &[String],
) -> String {
    let mut out = String::new();
    let is_coordinator = ctx.current_task.is_none();

    if is_coordinator && !prior_lines.is_empty() {
        let _ = writeln!(out, "\n近期群聊背景：");
        for line in prior_lines {
            let _ = writeln!(out, "{line}");
        }
    }

    let _ = writeln!(out, "\n用户原始需求：{}", ctx.request_text);
    if let Some(note) = ctx
        .collaboration
        .continuation_note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty())
    {
        let _ = writeln!(out, "用户最新继续指令：{note}");
    }

    let _ = writeln!(out, "\n本次协作参与成员：");
    for member in &ctx.participants {
        if member.id == ctx.agent_id {
            let _ = writeln!(out, "- {}（你）：{}", member.name, member.description);
        } else {
            let _ = writeln!(out, "- {}：{}", member.name, member.description);
        }
    }

    if ctx.tasks.is_empty() {
        let _ = writeln!(out, "\n当前协作任务状态：");
        let _ = writeln!(out, "- 已认领任务：无");
        let _ = writeln!(out, "- 已完成任务：无");
    } else {
        let _ = writeln!(out, "\n当前协作任务表：");
        for task in &ctx.tasks {
            let owner = if task.agent_id.as_deref() == Some(ctx.agent_id.as_str()) {
                format!("{}（你）", task.agent_name)
            } else {
                task.agent_name.clone()
            };
            let deps = if task.depends_on.is_empty() {
                String::new()
            } else {
                format!(" | 依赖：{}", task.depends_on.join("、"))
            };
            let status = if ctx
                .current_task
                .as_ref()
                .is_some_and(|current| current.id == task.id)
            {
                "执行中"
            } else {
                status_label(&task.status)
            };
            let _ = write!(
                out,
                "- [{}] {} | 负责人：{} | 状态：{status}{deps}",
                task.task_key, task.description, owner
            );
            if let Some(summary) = task
                .result_summary
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                let _ = write!(out, " | 结果：{}", truncate_chars(summary, 240));
            }
            if let Some(error) = task
                .error
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                let _ = write!(out, " | 失败原因：{}", truncate_chars(error, 200));
            }
            out.push('\n');
        }
    }

    if !handoff_lines.is_empty() {
        let _ = writeln!(out, "\n本轮已完成交接：");
        for line in handoff_lines {
            let _ = writeln!(out, "{line}");
        }
    }

    if let Some(current) = &ctx.current_task {
        let _ = writeln!(
            out,
            "\n你当前负责的任务：[{}] {}",
            current.task_key, current.description
        );
        if let Some(last_error) = current
            .last_error
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let _ = writeln!(out, "上次失败原因：{last_error}");
            out.push_str("请先验证前序已完成结果当前是否仍然有效；若有效，仅继续完成你负责的任务，不要重复执行已完成的前序工作。\n");
        }
        out.push_str("\n协作规则：\n");
        out.push_str("1. 只执行分配给你的当前任务，不要越界执行其他成员已认领、待执行或已完成的任务。\n");
        out.push_str("2. 正常完成时直接写出简洁清晰的群聊回复即可，无需附加协作决策块。\n");
        out.push_str("3. 仅在以下特殊情况时，在回复末尾附加 ```agentgroup-collab JSON 块：\n");
        out.push_str("   - 确认没有需要你处理的工作（静默退出，不输出正文）：{\"action\":\"skip\",\"reason\":\"简短原因\"}\n");
        out.push_str("   - 缺少外部条件或构建/发布失败需用户处理后继续：写出原因并附加 {\"action\":\"fail\",\"reason\":\"失败原因\"}\n");
        out.push_str("   - 验证未通过需其他成员返工修复（修复后自动重新唤醒你）：写出问题并附加 {\"action\":\"rework\",\"target\":\"成员名称\",\"task\":\"具体修复任务\",\"resume_self\":true}\n");
        out.push_str("   - 需要新增其他参与成员的协作任务：{\"action\":\"delegate\",\"delegate\":[{\"bot\":\"成员名称\",\"task\":\"具体任务\"}],\"wait_for\":[]}\n");
    } else {
        out.push_str("\n多 Bot 协作要求：\n");
        out.push_str("1. 你当前兼任本轮协作的临时协调者。先根据参与成员的职责、特长与禁忌及用户需求判断合理分工与前后依赖，不依赖用户的 @ 顺序，不要抢占更适合其他成员的工作，不要向成员分配其禁忌事项。\n");
        out.push_str("2. 仅安排当前需求真正需要的成员；无需参与的成员不要列入任务表，系统会让他们保持静默。\n");
        out.push_str("3. 执行分支：\n");
        out.push_str("   - 若你的工作存在前置依赖（需其他成员先完成），或本轮无需你执行操作：不要执行修改代码、提交、构建或发布等操作，不要输出多余说明文字，仅输出协作决策块并设置 \"silent\": true；系统会按依赖顺序调度前置成员，完成后自动携带结果唤醒你。\n");
        out.push_str("   - 若首步工作就由你负责且无前置依赖：直接完成你自己的那部分工作（不要代做其他成员的任务），写出简洁的群聊回复，并在回复末尾附上协作决策块，将你已完成的任务标记为 \"status\": \"done\"，其余成员任务按依赖列出。\n");
        out.push_str("4. 协作决策块必须放在回复最末尾，使用 ```agentgroup-collab 代码块与严格 JSON：\n");
        out.push_str("```agentgroup-collab\n");
        out.push_str("{\n");
        out.push_str("  \"action\": \"plan\",\n");
        out.push_str("  \"silent\": false,\n");
        out.push_str("  \"tasks\": [\n");
        out.push_str("    {\"id\": \"T1\", \"bot\": \"成员名称\", \"task\": \"具体工作内容\", \"depends_on\": [], \"status\": \"pending\"}\n");
        out.push_str("  ]\n");
        out.push_str("}\n");
        out.push_str("```\n");
        out.push_str("其中 bot 必须使用上方参与成员的完整名称，depends_on 填前置任务的 id 数组（无依赖填 []），你已在本轮完成的任务填 \"status\": \"done\"，待执行填 \"pending\"。若无人需要处理，请简要说明原因，或输出 {\"action\": \"skip\", \"reason\": \"简短原因\"}。\n");
    }

    out
}
