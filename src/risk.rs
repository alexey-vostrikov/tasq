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

/// Окно замера пропускной способности по умолчанию, дней.
pub const DEFAULT_WINDOW_DAYS: i64 = 30;

/// Веха: корневой эпик со сроком. Дата одна на веху, а не по одной на каждую задачу.
///
/// Почему так. `due_date` не ставится на задачи: 0 из 499 узлов при том, что вход есть с трёх
/// сторон. Агент, которого заставляют ставить дату задаче, пишет «сегодня плюс один», и риск
/// врёт красиво. Дата нужна там, где у неё есть смысл — у вехи; в RRL таких эпиков девять,
/// в ZSTD четыре, то есть шесть дат на проект вместо трёхсот.
#[derive(Debug, Clone, Serialize)]
pub struct Milestone {
    pub dot_id: String,
    pub title: String,
    pub due_date: String,
    /// Дней до срока; отрицательное — просрочено.
    pub days_left: i64,
    /// Открытых узлов в вехе: знаменатель, без которого «мало часов» ничего не значит.
    pub open_nodes: usize,
    /// Остаток часов по листьям; `None` — ни один открытый лист не оценён.
    pub open_hours: Option<f64>,
    /// Доля открытых листьев без оценки. Пока она велика, прогноз — враньё, и он это говорит.
    pub unestimated_share: Option<f64>,
    /// Фактическая пропускная способность: часы закрытого в день за окно.
    pub throughput_hours_per_day: Option<f64>,
    /// Сколько узлов закрывалось в день за окно: работает и без оценок.
    pub throughput_nodes_per_day: Option<f64>,
    pub window_days: i64,
    /// Прогноз даты окончания. `None` — считать не из чего, причина в `why_no_forecast`.
    pub forecast_day: Option<String>,
    /// Насколько прогноз позже срока, дней.
    pub days_late: Option<i64>,
    /// Почему прогноза нет — словами, а не пустым полем.
    pub why_no_forecast: Option<String>,
}

/// Вехи проекта: корневые эпики со сроком и прогноз по каждой.
///
/// Пропускная способность считается по проекту, а не по вехе: внутри одной вехи закрытий за
/// месяц может быть два, и «скорость» из двух точек — это шум, выданный за измерение.
pub fn milestones(
    conn: &Connection,
    project: &Project,
    window_days: i64,
) -> Result<Vec<Milestone>> {
    if window_days <= 0 {
        return Err(crate::error::Error::InvalidValue {
            field: "window-days".to_string(),
            value: format!("{window_days} (expected 1 or more)"),
        });
    }
    let now = OffsetDateTime::now_utc();
    let today = now.date();
    let since = iso_at(now - Duration::days(window_days));

    // Пропускная способность проекта за окно. Часы берутся по ЛИСТЬЯМ: у контейнера оценка
    // производная (§12.1), и посчитать его же ещё раз значило бы удвоить работу поддерева.
    let (closed_hours, closed_nodes): (f64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(CASE WHEN NOT EXISTS (
                    SELECT 1 FROM nodes c WHERE c.parent_id = n.id AND c.deleted_at IS NULL)
                 THEN COALESCE(n.estimated_hours, 0) ELSE 0 END), 0),
                COUNT(*)
         FROM nodes n
         WHERE n.project_id = ?1 AND n.deleted_at IS NULL
           AND n.id IN (SELECT h.node_id FROM node_status_history h
                         WHERE h.to_status = 'done' AND h.at >= ?2)",
        params![project.id, since],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let window = window_days as f64;
    let hours_per_day = if closed_hours > 0.0 {
        Some(closed_hours / window)
    } else {
        None
    };
    let nodes_per_day = if closed_nodes > 0 {
        Some(closed_nodes as f64 / window)
    } else {
        None
    };

    let mut stmt = conn.prepare(&format!(
        "SELECT e.id, e.path, e.title, e.due_date
         FROM v_node_effective e
         WHERE e.project_id = ?1 AND e.deleted_at IS NULL AND e.archived_at IS NULL
           AND e.depth = 1 AND e.due_date IS NOT NULL
           AND {}
         ORDER BY e.due_date, e.path",
        crate::status::not_terminal_sql("e.effective_status")
    ))?;
    let rows = stmt.query_map(params![project.id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (id, path, title, due_date) = row?;
        let Some(due) = crate::burnup::parse_day(&due_date) else {
            continue;
        };

        // Открытые листья вехи: работа, которую ещё делать. Контейнеры не считаются — их часы
        // это сумма детей, и посчитать их отдельно значило бы удвоить остаток.
        let open: (i64, f64, i64) = conn.query_row(
            &format!(
                "WITH RECURSIVE sub(node_id, steps) AS (
                   SELECT id, 0 FROM nodes WHERE id = ?1
                   UNION ALL
                   SELECT n.id, s.steps + 1 FROM sub s JOIN nodes n ON n.parent_id = s.node_id
                   WHERE s.steps < {}
                 )
                 SELECT COUNT(*),
                        COALESCE(SUM(COALESCE(n.estimated_hours, 0)), 0),
                        COALESCE(SUM(CASE WHEN n.estimated_hours IS NULL THEN 1 ELSE 0 END), 0)
                 FROM sub s
                 JOIN v_node_effective n ON n.id = s.node_id
                 WHERE n.deleted_at IS NULL AND n.archived_at IS NULL
                   AND NOT EXISTS (SELECT 1 FROM nodes c
                                    WHERE c.parent_id = n.id AND c.deleted_at IS NULL)
                   AND {}",
                crate::node::MAX_DEPTH,
                crate::status::not_terminal_sql("n.effective_status")
            ),
            params![id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, f64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )?;
        let (open_nodes, open_hours, unestimated) = open;
        let open_nodes = open_nodes as usize;
        // Ноль часов при непустом остатке значит «не оценено», а не «делать нечего»: различать
        // эти два случая обязательно, иначе пустая веха выглядела бы готовой.
        let open_hours = if open_nodes == 0 {
            Some(0.0)
        } else if unestimated as usize == open_nodes {
            None
        } else {
            Some(open_hours)
        };
        let unestimated_share = if open_nodes == 0 {
            None
        } else {
            Some(unestimated as f64 / open_nodes as f64)
        };

        let days_left = (due - today).whole_days();
        let (forecast_day, days_late, why) = match (open_hours, hours_per_day) {
            (None, _) => (
                None,
                None,
                Some(
                    "no open leaf in this milestone has an estimate: hours cannot be forecast, \
                     set them with `tasq set <ref> --estimate N`"
                        .to_string(),
                ),
            ),
            (Some(0.0), _) => (
                None,
                None,
                Some("nothing is open: the milestone is done".to_string()),
            ),
            (Some(_), None) => (
                None,
                None,
                Some(format!(
                    "no work closed in the last {window_days} day(s) with an estimate: throughput \
                     is unmeasured"
                )),
            ),
            (Some(remaining), Some(rate)) => {
                let days_needed = (remaining / rate).ceil() as i64;
                let finish = today + Duration::days(days_needed.max(0));
                (
                    Some(finish.to_string()),
                    Some((finish - due).whole_days()),
                    None,
                )
            }
        };

        out.push(Milestone {
            dot_id: project.dot_id(&path),
            title,
            due_date,
            days_left,
            open_nodes,
            open_hours,
            unestimated_share,
            throughput_hours_per_day: hours_per_day.map(|rate| (rate * 100.0).round() / 100.0),
            throughput_nodes_per_day: nodes_per_day.map(|rate| (rate * 100.0).round() / 100.0),
            window_days,
            forecast_day,
            days_late,
            why_no_forecast: why,
        });
    }
    Ok(out)
}
