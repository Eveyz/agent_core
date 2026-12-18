use super::types::SessionMeta;

pub const META_SELECT: &str = "SELECT id, title, summary, start_time, end_time, message_count, \
    COALESCE(prompt_count, 0), cwd, model_used, tags, \
    COALESCE(archived, 0), \
    COALESCE(parent_session_id, ''), COALESCE(session_type, 'main'), \
    COALESCE(process_time_ms, 0), COALESCE(thought_time_ms, 0), \
    COALESCE(mode, 'build'), \
    COALESCE(pinned_goal, ''), COALESCE(goal_completed, 0), \
    COALESCE(pinned, 0), COALESCE(pinned_at, ''), \
    COALESCE(active_skills, '[]'), \
    COALESCE(workspace_mode, 'direct'), COALESCE(isolation_kind, 'none'), \
    COALESCE(worktree_branch, ''), COALESCE(base_commit, ''), \
    COALESCE(source_project_path, ''), \
    created_at, updated_at FROM sessions";

pub fn row_to_meta(row: &rusqlite::Row) -> rusqlite::Result<SessionMeta> {
    let tags_str: String = row.get(9)?;
    let tags: Vec<String> = serde_json::from_str(&tags_str).unwrap_or_default();
    let parent: String = row.get(11)?;
    let stype: String = row.get(12)?;
    let pinned_goal: String = row.get(16)?;
    let active_skills_str: String = row.get(20)?;
    let active_skills: Vec<String> = serde_json::from_str(&active_skills_str).unwrap_or_default();
    Ok(SessionMeta {
        id: row.get(0)?,
        title: row.get(1)?,
        summary: row.get(2)?,
        start_time: row.get(3)?,
        end_time: row.get(4)?,
        message_count: row.get(5)?,
        prompt_count: row.get(6)?,
        cwd: row.get(7)?,
        model_used: row.get(8)?,
        tags,
        archived: row.get::<_, i32>(10)? != 0,
        parent_session_id: if parent.is_empty() {
            None
        } else {
            Some(parent)
        },
        session_type: stype,
        process_time_ms: row.get::<_, i64>(13)? as u64,
        thought_time_ms: row.get::<_, i64>(14)? as u64,
        mode: row.get(15)?,
        pinned_goal: if pinned_goal.is_empty() {
            None
        } else {
            Some(pinned_goal)
        },
        goal_completed: row.get::<_, i32>(17)? != 0,
        pinned: row.get::<_, i32>(18)? != 0,
        pinned_at: row.get(19)?,
        active_skills,
        workspace_mode: row.get(21)?,
        isolation_kind: row.get(22)?,
        worktree_branch: row.get(23)?,
        base_commit: row.get(24)?,
        source_project_path: row.get(25)?,
        created_at: row.get(26)?,
        updated_at: row.get(27)?,
    })
}
