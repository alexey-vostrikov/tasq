//! Риск, который виден в данных без единой даты, введённой руками.
//!
//! Зачем отдельно от просрочки. `tasq risk` считал только отставание от `due_date`, а срок
//! ставят редко: отчёт говорил «проверять нечего» на проекте, где работы стоит месяцами. Между
//! тем признаки риска уже накапливаются в базе и ни одного поля, которое надо заполнять
//! вручную, не требуют:
//!
//! - **застой** — узел не менял статус и не получал комментария N дней (`node_status_history.at`,
//!   `comments.created_at`, `nodes.updated_at`);
//! - **висящая работа** — в узле записан `in_progress`, а живой аренды нет: работа начата и
//!   брошена. Именно этот случай читается как «в работе» в `node_get` и отсутствует на доске;
//! - **блокер без владельца** — ребро `blocks` на узел, который никто не держит и не начал:
//!   ожидание, которого никто не разблокирует;
//! - **пустой контейнер** — эпик без задач; задача, оценённая больше чем в 8 ч, без подзадач
//!   (такая работа не начнётся, её никто не разобьёт сам);
//! - **неоценённое в открытой работе** — фактор, который 35.1 закрыл гейтом на входе, но уже
//!   заведённые узлы он не лечит.
//!
//! Просрочка по `due_date` остаётся отдельной проверкой и считается там же, где считалась
//! (`burnup::at_risk`): смешивать «срок прошёл» с «работа стоит» значило бы потерять разницу
//! между ними в одной цифре.

use rusqlite::{Connection, params};
use serde::Serialize;
use time::{Duration, OffsetDateTime};

use crate::db::iso_at;
use crate::error::Result;
use crate::project::Project;

/// Сколько дней без изменений считать застоем по умолчанию.
pub const DEFAULT_STALE_DAYS: i64 = 7;

/// Порог «крупная задача без подзадач»: часы, после которых работа не делается одним заходом.
const BIG_TASK_HOURS: f64 = 8.0;

/// Одна находка: что именно не так и с чем.
#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    /// Имя проверки — то же, что в сводке: по нему находку ищут глазами.
    pub check: &'static str,
    pub dot_id: String,
    pub title: String,
    /// Подробность, ради которой находка и нужна: «14 дней без изменений», «держит agent-a до …».
    pub detail: String,
}

/// Сводка по проверке: имя и сколько нашлось.
#[derive(Debug, Clone, Serialize)]
pub struct CheckSummary {
    pub check: &'static str,
    pub found: usize,
    /// Что проверялось — чтобы ноль читался как «посмотрели и не нашли», а не как «не смотрели».
    pub looked_at: usize,
}

/// Отчёт целиком.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub stale_days: i64,
    pub findings: Vec<Finding>,
    pub checks: Vec<CheckSummary>,
    /// Живых узлов в проекте: знаменатель для «нечего проверять».
    pub nodes: usize,
}

impl Report {
    pub fn is_empty(&self) -> bool {
        self.findings.is_empty()
    }
}

/// Проверки без дат: застой, брошенная работа, блокер без владельца, пустой контейнер, оценка.
pub fn without_dates(conn: &Connection, project: &Project, stale_days: i64) -> Result<Report> {
    if stale_days < 0 {
        return Err(crate::error::Error::InvalidValue {
            field: "stale-days".to_string(),
            value: format!("{stale_days} (expected 0 or more)"),
        });
    }
    let now = OffsetDateTime::now_utc();
    let cutoff = iso_at(now - Duration::days(stale_days));

    let mut findings = Vec::new();
    let mut checks = Vec::new();

    let stale = stale(conn, project, &cutoff, stale_days)?;
    checks.push(CheckSummary {
        check: "stale",
        found: stale.0.len(),
        looked_at: stale.1,
    });
    findings.extend(stale.0);

    let dangling = dangling_work(conn, project, &iso_at(now))?;
    checks.push(CheckSummary {
        check: "dangling-work",
        found: dangling.0.len(),
        looked_at: dangling.1,
    });
    findings.extend(dangling.0);

    let ownerless = ownerless_blockers(conn, project, &iso_at(now))?;
    checks.push(CheckSummary {
        check: "ownerless-blocker",
        found: ownerless.0.len(),
        looked_at: ownerless.1,
    });
    findings.extend(ownerless.0);

    let empty = empty_containers(conn, project)?;
    checks.push(CheckSummary {
        check: "empty-container",
        found: empty.0.len(),
        looked_at: empty.1,
    });
    findings.extend(empty.0);

    let unestimated = unestimated_open_work(conn, project)?;
    checks.push(CheckSummary {
        check: "unestimated",
        found: unestimated.0.len(),
        looked_at: unestimated.1,
    });
    findings.extend(unestimated.0);

    let nodes: usize = conn.query_row(
        "SELECT COUNT(*) FROM nodes WHERE project_id = ?1 AND deleted_at IS NULL",
        params![project.id],
        |row| row.get::<_, i64>(0),
    )? as usize;

    Ok(Report {
        stale_days,
        findings,
        checks,
        nodes,
    })
}

/// Застой: живой узел, которого не касались `stale_days` дней.
///
/// Последнее касание — максимум из трёх источников, и это не перестраховка: статус меняет
/// `node_status_history`, комментарий живёт в `comments`, а правка поля — только в
/// `nodes.updated_at`. Взять один значило бы объявить застоем узел, о котором каждый день
/// пишут в комментариях.
fn stale(
    conn: &Connection,
    project: &Project,
    cutoff: &str,
    stale_days: i64,
) -> Result<(Vec<Finding>, usize)> {
    let mut stmt = conn.prepare(&format!(
        "SELECT e.path, e.title, e.created_at, e.updated_at,
                (SELECT MAX(h.at) FROM node_status_history h WHERE h.node_id = e.id) AS last_status,
                (SELECT MAX(c.created_at) FROM comments c
                  WHERE c.node_id = e.id AND c.deleted_at IS NULL) AS last_comment
         FROM v_node_effective e
         WHERE e.project_id = ?1 AND e.deleted_at IS NULL AND e.archived_at IS NULL
           AND {}",
        crate::status::not_terminal_sql("e.effective_status")
    ))?;
    let rows = stmt.query_map(params![project.id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
        ))
    })?;

    let mut out = Vec::new();
    let mut looked_at = 0usize;
    for row in rows {
        let (path, title, created, updated, last_status, last_comment) = row?;
        looked_at += 1;
        // Моменты в базе — один формат, поэтому сравнение строк совпадает со сравнением времени.
        let last = [Some(created), Some(updated), last_status, last_comment]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or_default();
        if last.as_str() > cutoff {
            continue;
        }
        out.push(Finding {
            check: "stale",
            dot_id: project.dot_id(&path),
            title,
            detail: format!("no change for {stale_days}+ days (last {})", day_of(&last)),
        });
    }
    Ok((out, looked_at))
}

/// Брошенная работа: в узле записан `in_progress`, а живой аренды нет.
///
/// Так выглядит работа, которую начали и не закрыли: срок аренды истёк, узел остался
/// `in_progress` в колонке. На доске его нет (статус выводится из аренды), поэтому без этой
/// проверки он не виден нигде.
///
/// Держатель берётся из последней попытки, а не из `v_node_effective`: представление отдаёт
/// аренду только живую (схема v5), и на истёкшей оно молчит — то есть именно тот, кто работу
/// бросил, из вида пропадает. Назвать его важнее, чем сэкономить один подзапрос.
fn dangling_work(conn: &Connection, project: &Project, now: &str) -> Result<(Vec<Finding>, usize)> {
    let mut stmt = conn.prepare(
        "SELECT e.path, e.title,
                (SELECT a.holder FROM attempts a WHERE a.node_id = e.id
                  ORDER BY a.id DESC LIMIT 1) AS last_holder,
                (SELECT a.expires_at FROM attempts a WHERE a.node_id = e.id
                  ORDER BY a.id DESC LIMIT 1) AS last_expires
         FROM v_node_effective e
         WHERE e.project_id = ?1 AND e.deleted_at IS NULL AND e.archived_at IS NULL
           AND e.status = 'in_progress'
           AND NOT EXISTS (SELECT 1 FROM attempts a
                            WHERE a.node_id = e.id AND a.ended_at IS NULL AND a.expires_at > ?2)",
    )?;
    let rows = stmt.query_map(params![project.id, now], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?;

    let mut out = Vec::new();
    let mut looked_at = 0usize;
    for row in rows {
        let (path, title, holder, expires) = row?;
        looked_at += 1;
        out.push(Finding {
            check: "dangling-work",
            dot_id: project.dot_id(&path),
            title,
            detail: match (holder, expires) {
                (Some(holder), Some(expires)) => format!(
                    "held by {holder} until {}, lease expired and nobody took over",
                    day_of(&expires)
                ),
                (Some(holder), None) => format!("held by {holder}, no live lease"),
                _ => "marked in_progress, nobody ever held it".to_string(),
            },
        });
    }
    Ok((out, looked_at))
}

/// Блокер без владельца: узел ждёт другой узел, которым никто не занимается.
///
/// Владелец — тот, у кого живая аренда либо чей эффективный статус `in_progress`. Проверяется
/// именно блокирующий (на него указывает ребро `blocks`), а не блокируемый: ждут его.
fn ownerless_blockers(
    conn: &Connection,
    project: &Project,
    now: &str,
) -> Result<(Vec<Finding>, usize)> {
    let mut stmt = conn.prepare(&format!(
        "SELECT waiter.path, waiter.title, blocker.path, blocker.title, blocker.assigned_to
         FROM edges e
         JOIN v_node_effective waiter ON waiter.id = e.from_node
         JOIN v_node_effective blocker ON blocker.id = e.to_node
         WHERE e.kind = 'blocks'
           AND waiter.project_id = ?1
           AND waiter.deleted_at IS NULL AND waiter.archived_at IS NULL
           AND blocker.deleted_at IS NULL AND {}
           AND NOT EXISTS (SELECT 1 FROM attempts a
                            WHERE a.node_id = blocker.id AND a.ended_at IS NULL
                              AND a.expires_at > ?2)
           AND blocker.effective_status NOT IN ('in_progress', 'review')
         ORDER BY waiter.path",
        crate::status::not_terminal_sql("blocker.effective_status")
    ))?;
    let rows = stmt.query_map(params![project.id, now], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
        ))
    })?;

    let mut out = Vec::new();
    let mut looked_at = 0usize;
    for row in rows {
        let (waiter_path, waiter_title, blocker_path, blocker_title, assignee) = row?;
        looked_at += 1;
        out.push(Finding {
            check: "ownerless-blocker",
            dot_id: project.dot_id(&waiter_path),
            title: waiter_title,
            detail: format!(
                "waits for {} «{blocker_title}», which nobody {}",
                project.dot_id(&blocker_path),
                match assignee {
                    Some(who) => format!("started (assigned to {who})"),
                    None => "started".to_string(),
                }
            ),
        });
    }
    Ok((out, looked_at))
}

/// Пустой контейнер: эпик без задач и оценённая больше чем в 8 ч задача без подзадач.
fn empty_containers(conn: &Connection, project: &Project) -> Result<(Vec<Finding>, usize)> {
    let mut stmt = conn.prepare(&format!(
        "SELECT e.path, e.title, e.kind, e.estimated_hours,
                (SELECT COUNT(*) FROM nodes c
                  WHERE c.parent_id = e.id AND c.deleted_at IS NULL) AS children
         FROM v_node_effective e
         WHERE e.project_id = ?1 AND e.deleted_at IS NULL AND e.archived_at IS NULL
           AND {}",
        crate::status::not_terminal_sql("e.effective_status")
    ))?;
    let rows = stmt.query_map(params![project.id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<f64>>(3)?,
            row.get::<_, i64>(4)?,
        ))
    })?;

    let mut out = Vec::new();
    let mut looked_at = 0usize;
    for row in rows {
        let (path, title, kind, hours, children) = row?;
        looked_at += 1;
        if children > 0 {
            continue;
        }
        let detail = match kind.as_str() {
            "epic" => "epic with no tasks".to_string(),
            _ => match hours {
                Some(hours) if hours > BIG_TASK_HOURS => format!(
                    "{kind} of {hours}h with no subtasks: too big to start, nobody will split it"
                ),
                _ => continue,
            },
        };
        out.push(Finding {
            check: "empty-container",
            dot_id: project.dot_id(&path),
            title,
            detail,
        });
    }
    Ok((out, looked_at))
}

/// Неоценённое в открытой работе — с учётом правила «у контейнера оценка из детей».
fn unestimated_open_work(conn: &Connection, project: &Project) -> Result<(Vec<Finding>, usize)> {
    let mut stmt = conn.prepare(&format!(
        "SELECT e.path, e.title, e.kind, e.estimated_hours, p.child_hours
         FROM v_node_effective e
         LEFT JOIN v_node_progress p ON p.node_id = e.id
         WHERE e.project_id = ?1 AND e.deleted_at IS NULL AND e.archived_at IS NULL
           AND e.kind IN ('task', 'subtask')
           AND {}",
        crate::status::not_terminal_sql("e.effective_status")
    ))?;
    let rows = stmt.query_map(params![project.id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<f64>>(3)?,
            row.get::<_, Option<f64>>(4)?,
        ))
    })?;

    let mut out = Vec::new();
    let mut looked_at = 0usize;
    for row in rows {
        let (path, title, kind, own, child) = row?;
        looked_at += 1;
        // У контейнера считается сумма детей (spec §12.1); у листа — своё поле.
        let effective = child.or(own);
        if effective.is_some() {
            continue;
        }
        out.push(Finding {
            check: "unestimated",
            dot_id: project.dot_id(&path),
            title,
            detail: format!("{kind} with no estimate: it cannot be claimed (ESTIMATE_REQUIRED)"),
        });
    }
    Ok((out, looked_at))
}

/// Дата из отметки времени: «2026-12-07T11:33:48.557Z» → «2026-12-07».
fn day_of(stamp: &str) -> &str {
    stamp.split('T').next().unwrap_or(stamp)
}
