//! Метрики вызовов: сколько, как долго и чем кончилось.
//!
//! Зачем отдельный файл, а не таблица в базе. Метрика — это запись, а чтение базы по решению
//! TASQDEV-19 не пишет ничего: именно на этом держится обещание «сто читателей проходят сто из
//! ста». Положи метрику в основную базу — и каждая читающая команда снова берёт блокировку
//! записи, только теперь ради счётчика. Поэтому метрики живут рядом (`<имя>-metrics.db`): своя
//! блокировка, своя жизнь, и потеря этого файла ничего не значит.
//!
//! Что записывается: имя операции (команда CLI или инструмент MCP), длительность, исход (`ok` либо
//! код ошибки — те же 84 кода, что печатает `error[CODE]`), и сколько раз пришлось повторить из-за
//! занятости. Последнее — единственный способ узнать цену блокировок: сами повторы видны только в
//! коде, а их число и съеденное время не видно нигде.
//!
//! Чего здесь нет: сэмплирования и порогов. Записывается каждый вызов: их десятки-сотни в день, а
//! «редкие медленные» — ровно то, что нужно видеть, и выборка их как раз выбросила бы.
//!
//! Запись — best-effort. Сбой метрики не имеет права уронить команду: инструмент, который
//! отказывается работать из-за сломанного счётчика, хуже, чем инструмент без счётчика.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;
use serde::Serialize;

use crate::error::Result;

/// Имя файла метрик рядом с базой: `hermes.db` → `hermes-metrics.db`.
///
/// Рядом с **настоящим** файлом, а не рядом с путём, которым к нему пришли. Замер на живой базе:
/// `~/.tasq/tasq.db` — символическая ссылка на `~/.local/share/tasq/hermes.db`, и пока путь не
/// разрешался, один и тот же трекер имел два счётчика — 52 вызова по одному адресу и 1 по другому.
/// Счётчик принадлежит базе, а не маршруту к ней, поэтому ссылки разрешаются; если разрешить
/// нельзя (файла ещё нет), остаётся исходный путь.
pub fn path(db_path: &Path) -> PathBuf {
    let real = fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf());
    let stem = real
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "tasq".to_string());
    real.with_file_name(format!("{stem}-metrics.db"))
}

/// Схема: одна таблица и один индекс по времени.
///
/// Ни внешних ключей, ни ссылок на узлы: метрика не должна зависеть от того, что происходит с
/// данными, и обязана пережить удаление проекта, к которому относился вызов.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS calls (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  at          TEXT NOT NULL,
  operation   TEXT NOT NULL,
  duration_ms INTEGER NOT NULL,
  outcome     TEXT NOT NULL,
  retries     INTEGER NOT NULL DEFAULT 0,
  -- 1 — команда интерактивная: её длительность означает время, которое человек провёл за
  -- экраном, а не работу трекера. Сумма и перцентили такие записи не учитывают.
  interactive INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_calls_at ON calls(at);
CREATE INDEX IF NOT EXISTS idx_calls_operation ON calls(operation, at);
";

/// Сколько дней метрики живут по умолчанию.
///
/// Месяц, а не год: вопрос, на который они отвечают, — «что происходит сейчас» (выросло ли время
/// ответа, посыпались ли отказы), и годовая давность тут только мешает сравнением с другим
/// инструментом на другой машине.
pub const KEEP_DAYS: i64 = 30;

/// Команды, длительность которых измеряет человек, а не трекер.
///
/// Список, а не флаг у каждой команды: интерактивность — свойство трёх команд, и объявление в
/// одном месте отвечает на вопрос «почему эта запись не в сумме» без чтения обработчиков. Ошибка
/// здесь видна сразу: `tasq stat` покажет запуски отдельной строкой без миллисекунд.
pub const INTERACTIVE: &[&str] = &["tui", "serve", "mcp"];

/// Интерактивна ли команда.
pub fn is_interactive(operation: &str) -> bool {
    INTERACTIVE.contains(&operation)
}

/// Записать один вызов. Ошибки глушатся: метрика не важнее работы.
///
/// Признак интерактивности выводится из имени операции, а не передаётся вызывающим: иначе
/// четвёртый вызывающий забудет его, и в сумму снова попадут часы, проведённые за экраном.
pub fn record(db_path: &Path, operation: &str, elapsed: Duration, outcome: &str, retries: u32) {
    let _ = record_checked(db_path, operation, elapsed, outcome, retries);
}

fn record_checked(
    db_path: &Path,
    operation: &str,
    elapsed: Duration,
    outcome: &str,
    retries: u32,
) -> Result<()> {
    // Основной базы может не быть вовсе (команда до `init`): тогда и метрики не нужны.
    if !db_path.is_file() {
        return Ok(());
    }
    let conn = open(&path(db_path))?;
    conn.execute(
        "INSERT INTO calls (at, operation, duration_ms, outcome, retries, interactive)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            crate::db::now_iso(),
            operation,
            elapsed.as_millis() as i64,
            outcome,
            retries as i64,
            i64::from(is_interactive(operation))
        ],
    )?;
    Ok(())
}

fn open(file: &Path) -> Result<Connection> {
    let conn = Connection::open(file)?;
    // Короткий таймаут: метрика — фон, и стоять в очереди за блокировкой ей незачем.
    conn.execute_batch(&format!(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = {};",
        crate::db::DEFAULT_BUSY_MS
    ))?;
    conn.execute_batch(SCHEMA)?;
    // Схема метрик не версионируется: она вспомогательная и должна пережить любой выпуск.
    // Колонка добавляется с дефолтом, поэтому старые строки (все неинтерактивные) остаются
    // верными без переписывания, а ошибка «колонка уже есть» ожидаема и глушится.
    let _ = conn.execute(
        "ALTER TABLE calls ADD COLUMN interactive INTEGER NOT NULL DEFAULT 0",
        [],
    );
    // Уже накопленные строки интерактивных команд тоже помечаются: без этого «16 часов» остались
    // бы в отчёте навсегда, а новые записи считались бы правильно — то есть ошибка чинилась бы
    // только для будущего, что читается как «врут старые данные, зато новые верные».
    // Запрос идёт по индексу `idx_calls_operation` и обновляет только неразмеченные строки.
    if let Ok(mut stmt) =
        conn.prepare("UPDATE calls SET interactive = 1 WHERE operation = ?1 AND interactive = 0")
    {
        for operation in INTERACTIVE {
            let _ = stmt.execute(rusqlite::params![operation]);
        }
    }
    Ok(conn)
}

/// Сколько раз отступали из-за занятости — процесс целиком.
///
/// Счётчик общий на процесс (`AtomicU32`), а не возвращаемое значение каждого вызова: повтор
/// случается глубоко внутри `write_tx`, и протаскивать счётчик через тридцать вызовов значило бы
/// менять их подписи ради числа в отчёте.
static RETRIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Отметить один повтор.
pub fn count_retry() {
    RETRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Сколько повторов накопилось и обнулить счётчик.
pub fn take_retries() -> u32 {
    RETRIES.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// Счётчик по одному исходу.
#[derive(Debug, Clone, Serialize)]
pub struct OutcomeCount {
    pub outcome: String,
    pub calls: i64,
}

/// Строка по операции: сколько раз звали и как долго это было.
#[derive(Debug, Clone, Serialize)]
pub struct OperationRow {
    pub operation: String,
    pub calls: i64,
    pub p50_ms: i64,
    pub p95_ms: i64,
    pub max_ms: i64,
    pub failures: i64,
}

/// Аренды и журнал — то, что `doctor` показывает снимком, а здесь нужно числом за период.
///
/// Ни одна из этих цифр не пишется: они читаются из основной базы в режиме только-чтение, потому
/// что вопрос «сколько аренд истекает без закрытия» задаётся часто, а сто́ит одного индекса.
#[derive(Debug, Clone, Serialize)]
pub struct Leases {
    /// Аренды, которые сейчас держат: не закрыты и не просрочены.
    pub live: i64,
    /// Просроченные, но не закрытые: работа, брошенная без отчёта.
    pub expired_open: i64,
    /// Сколько аренд истекло без закрытия за окно отчёта.
    ///
    /// Считается по моменту истечения (`expires_at`), а не по началу: аренда, взятая до окна и
    /// истёкшая внутри него, — тоже истечение этого периода, и пропускать её значит занижать
    /// ответ ровно на длинные работы, из-за которых вопрос и задан.
    pub expired_in_window: i64,
    /// Доля истёкших среди закрытых за окно аренд, в процентах.
    ///
    /// Отдельной цифрой, а не «сколько истекло»: десяток истечений при сотне закрытий — норма
    /// длинных работ, а тот же десяток при пятнадцати закрытиях — сигнал, что TTL не подходит.
    /// Абсолютное число этого различия не показывает. `None` — за окно ничего не закрывалось.
    pub expired_share: Option<f64>,
    /// Открытых резерваций (обещаний, а не аренд).
    pub reservations: i64,
    /// Размер журнала (`-wal`) в байтах: сколько сейчас не перелито в основной файл.
    pub journal_bytes: u64,
}

/// Итог `tasq stat`.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub metrics_path: String,
    /// С какого момента считается — по нему же обрезаются старые записи.
    pub since: String,
    pub present: bool,
    pub calls: i64,
    pub failures: i64,
    pub retries: i64,
    /// Длительность всех неинтерактивных вызовов вместе: «сколько времени ушло на трекер».
    ///
    /// Без `tui`, `serve` и `mcp`: у них длительность — время, проведённое человеком за экраном.
    /// Прежде они попадали в сумму, и `tasq stat` показывал «16 часов» на базе, где трекер
    /// работал секунды.
    pub total_ms: i64,
    /// Сколько раз запускали интерактивные команды за окно. Отдельным числом, без миллисекунд.
    pub interactive_runs: i64,
    pub by_outcome: Vec<OutcomeCount>,
    pub by_operation: Vec<OperationRow>,
    /// Аренды и журнал; `None` — базы нет (команда до `init`).
    pub leases: Option<Leases>,
    /// Сколько записей удалено как устаревшие (`--prune`).
    pub pruned: i64,
}

/// Аренды, просрочки и размер журнала — чтением, без единой записи.
///
/// Ошибка чтения здесь не роняет отчёт: метрики важнее, чем сопутствующая цифра, и отчёт без
/// раздела аренд полезнее отказа целиком.
fn lease_figures(db_path: &Path, since: &str) -> Option<Leases> {
    let conn = Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(Duration::from_millis(u64::from(crate::db::DEFAULT_BUSY_MS)))
        .ok()?;
    let now = crate::db::now_iso();
    let live: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM attempts WHERE ended_at IS NULL AND expires_at > ?1",
            rusqlite::params![now],
            |row| row.get(0),
        )
        .ok()?;
    let expired_open: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM attempts WHERE ended_at IS NULL AND expires_at <= ?1",
            rusqlite::params![now],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let expired_in_window: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM attempts WHERE end_reason = 'expired' AND expires_at >= ?1",
            rusqlite::params![since],
            |row| row.get(0),
        )
        .unwrap_or(0);
    // Знаменатель — все аренды, закрытые за окно любым исходом: доля истечений имеет смысл
    // только рядом с тем, сколько работ вообще закончилось.
    let closed_in_window: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM attempts
             WHERE end_reason IS NOT NULL AND ended_at >= ?1",
            rusqlite::params![since],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let expired_share = if closed_in_window == 0 {
        None
    } else {
        Some(100.0 * expired_in_window as f64 / closed_in_window as f64)
    };
    let reservations: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM reservations WHERE released_at IS NULL AND expires_at > ?1",
            rusqlite::params![now],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let journal_bytes = std::fs::metadata(db_path.with_extension("db-wal"))
        .map(|meta| meta.len())
        .unwrap_or(0);
    Some(Leases {
        live,
        expired_open,
        expired_in_window,
        expired_share,
        reservations,
        journal_bytes,
    })
}

/// Начало окна отчёта: `24h`, `7d`, `30d` или готовая метка времени.
///
/// Один разбор на CLI и MCP: у MCP нет своего разбора аргументов, и второй экземпляр этой логики
/// означал бы, что `--since 7d` и `since: "7d"` когда-нибудь разойдутся. Опечатка — отказ, а не
/// тихий отчёт за сутки: отчёт не за тот период даёт неверный вывод о собственной работе.
pub fn parse_window(value: Option<&str>) -> Result<String> {
    let now = time::OffsetDateTime::now_utc();
    let Some(text) = value else {
        return Ok(crate::db::iso_at(now - time::Duration::hours(24)));
    };
    let text = text.trim();
    for (suffix, hours) in [("h", 1_i64), ("d", 24)] {
        if let Some(number) = text.strip_suffix(suffix) {
            let amount: i64 = number.parse().map_err(|_| invalid_window(text))?;
            if amount <= 0 {
                return Err(invalid_window(text));
            }
            return Ok(crate::db::iso_at(
                now - time::Duration::hours(amount * hours),
            ));
        }
    }
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .map(crate::db::iso_at)
        .map_err(|_| invalid_window(text))
}

fn invalid_window(text: &str) -> crate::error::Error {
    crate::error::Error::InvalidValue {
        field: "since".to_string(),
        value: format!("{text} (expected 24h, 7d, 30d or an RFC 3339 timestamp)"),
    }
}

/// Отчёт по метрикам.
///
/// `since` — начало окна в ISO; `prune` удаляет записи старше окна хранения (не окна отчёта):
/// иначе таблица растёт вечно — ровно та беда, которую мы лечим в 20.7, только на счётчике.
pub fn report(db_path: &Path, since: &str, prune: bool) -> Result<Report> {
    let file = path(db_path);
    let mut report = Report {
        metrics_path: file.display().to_string(),
        since: since.to_string(),
        present: file.is_file(),
        calls: 0,
        failures: 0,
        retries: 0,
        total_ms: 0,
        interactive_runs: 0,
        by_outcome: Vec::new(),
        by_operation: Vec::new(),
        leases: lease_figures(db_path, since),
        pruned: 0,
    };
    if !report.present {
        return Ok(report);
    }
    let conn = open(&file)?;

    if prune {
        let cutoff =
            crate::db::iso_at(time::OffsetDateTime::now_utc() - time::Duration::days(KEEP_DAYS));
        report.pruned =
            conn.execute("DELETE FROM calls WHERE at < ?1", rusqlite::params![cutoff])? as i64;
    }

    let window = "at >= ?1";
    report.interactive_runs = conn.query_row(
        &format!("SELECT COUNT(*) FROM calls WHERE {window} AND interactive = 1"),
        rusqlite::params![since],
        |row| row.get(0),
    )?;
    // `calls` считает только неинтерактивные: иначе «560 вызовов» смешивает обращения и запуски
    // программы, а доля отказов делится на всё подряд.
    report.calls = conn.query_row(
        &format!("SELECT COUNT(*) FROM calls WHERE {window} AND interactive = 0"),
        rusqlite::params![since],
        |row| row.get(0),
    )?;
    // Сумма — только по неинтерактивным вызовам: время, которое человек провёл в TUI, — это его
    // время, а не работа трекера, и складывать их в одно число значит отвечать не на тот вопрос.
    report.total_ms = conn.query_row(
        &format!(
            "SELECT COALESCE(SUM(duration_ms), 0) FROM calls WHERE {window} AND interactive = 0"
        ),
        rusqlite::params![since],
        |row| row.get(0),
    )?;
    report.retries = conn.query_row(
        &format!("SELECT COALESCE(SUM(retries), 0) FROM calls WHERE {window}"),
        rusqlite::params![since],
        |row| row.get(0),
    )?;
    report.failures = conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM calls WHERE {window} AND interactive = 0 AND outcome <> 'ok'"
        ),
        rusqlite::params![since],
        |row| row.get(0),
    )?;

    let mut stmt = conn.prepare(&format!(
        "SELECT outcome, COUNT(*) FROM calls WHERE {window} GROUP BY outcome ORDER BY 2 DESC"
    ))?;
    report.by_outcome = stmt
        .query_map(rusqlite::params![since], |row| {
            Ok(OutcomeCount {
                outcome: row.get(0)?,
                calls: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    report.by_operation = per_operation(&conn, since)?;
    Ok(report)
}

/// Перцентили по операциям.
///
/// Считаются не в SQL, а выборкой длительностей: у SQLite нет функции перцентиля, а выражение
/// вида `LIMIT 1 OFFSET (COUNT(*)*0.95)` требует двух запросов на каждую строку и на сотнях
/// операций становится медленнее самого отчёта. Список операций мал, поэтому честнее прочитать
/// числа и посчитать их в Rust — там формула видна и проверяема тестом.
fn per_operation(conn: &Connection, since: &str) -> Result<Vec<OperationRow>> {
    let mut names: Vec<String> = conn
        // Интерактивные операции в таблицу не входят: их «длительность» — время за экраном, и
        // рядом с миллисекундами вызовов она читается как «трекер тормозил полдня».
        .prepare(
            "SELECT DISTINCT operation FROM calls WHERE at >= ?1 AND interactive = 0 ORDER BY 1",
        )?
        .query_map(rusqlite::params![since], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    names.sort();

    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        let mut durations: Vec<i64> = conn
            .prepare("SELECT duration_ms FROM calls WHERE operation = ?1 AND at >= ?2")?
            .query_map(rusqlite::params![name, since], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        durations.sort_unstable();
        let failures: i64 = conn.query_row(
            "SELECT COUNT(*) FROM calls WHERE operation = ?1 AND at >= ?2 AND outcome <> 'ok'",
            rusqlite::params![name, since],
            |row| row.get(0),
        )?;
        rows.push(OperationRow {
            operation: name,
            calls: durations.len() as i64,
            p50_ms: percentile(&durations, 50.0),
            p95_ms: percentile(&durations, 95.0),
            max_ms: durations.last().copied().unwrap_or(0),
            failures,
        });
    }
    Ok(rows)
}

/// Перцентиль по отсортированному ряду, методом ближайшего ранга.
///
/// Ранг, а не интерполяция: длительность — целое число миллисекунд, и «p95 = 42,7 мс» было бы
/// точностью, которой у замера нет. Пустой ряд даёт ноль — так вызывающий не обязан проверять.
fn percentile(sorted: &[i64], percent: f64) -> i64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((percent / 100.0) * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}

/// Размер файла метрик — для `doctor`.
pub fn size(db_path: &Path) -> u64 {
    fs::metadata(path(db_path))
        .map(|meta| meta.len())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Границы перцентиля: ранг, а не интерполяция, и пустой ряд не паника.
    #[test]
    fn percentiles_take_the_nearest_rank() {
        assert_eq!(percentile(&[], 50.0), 0);
        assert_eq!(percentile(&[7], 95.0), 7);
        assert_eq!(percentile(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 50.0), 5);
        assert_eq!(percentile(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 95.0), 10);
        // Двадцать значений: p95 — девятнадцатое, а не двадцатое и не интерполяция.
        let twenty: Vec<i64> = (1..=20).collect();
        assert_eq!(percentile(&twenty, 95.0), 19);
    }

    /// Час, проведённый в TUI, не попадает в сумму длительностей вызовов.
    ///
    /// Живой случай: `tasq stat` печатал «58 674 231 мс всего» (16 часов) на базе, где трекер
    /// работал секунды, — потому что две сессии TUI держали открытыми полдня, а `record` писал
    /// время от старта процесса. Сумма отвечает на вопрос «сколько времени ушло на трекер», и
    /// ответ «столько, сколько вы сидели за экраном» — не тот.
    #[test]
    fn a_hours_long_tui_session_does_not_inflate_the_total() {
        let dir = std::env::temp_dir().join(format!(
            "tasq-metrics-interactive-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db = dir.join("tasq.db");
        // `record` пишет только рядом с существующей базой; файл нужен как признак «база есть».
        std::fs::write(&db, b"").expect("база-заглушка");

        record(&db, "tui", Duration::from_secs(53_189), "ok", 0);
        record(&db, "show", Duration::from_millis(12), "ok", 0);
        record(&db, "show", Duration::from_millis(30), "ok", 0);

        let report = report(&db, "1970-01-01T00:00:00.000Z", false).expect("отчёт");
        assert_eq!(
            report.total_ms, 42,
            "в сумму попал TUI: {} мс",
            report.total_ms
        );
        assert_eq!(report.calls, 2, "вызовов трекера — два");
        assert_eq!(report.interactive_runs, 1, "запуск TUI виден отдельно");
        assert!(
            report.by_operation.iter().all(|row| row.operation != "tui"),
            "TUI не должен стоять в таблице операций рядом с вызовами"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Доля истечений считается от закрытых аренд, а не от взятых.
    ///
    /// Проверяется на подготовленной базе: три закрытых работы и одна истёкшая — это 25 %, и
    /// именно это число отличает «норму длинных работ» от «TTL не подходит». Абсолютное число
    /// истечений такого различия не даёт: десять истечений при сотне закрытий и при пятнадцати —
    /// один и тот же счётчик и противоположные выводы.
    #[test]
    fn the_share_of_expired_leases_is_counted_against_closed_ones() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-metrics-share-{nanos}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("tasq.db");
        crate::db::init_at(&path, "SHR", "Доли").expect("init");

        let conn = crate::db::open(&path).expect("open");
        let project_id: i64 = conn
            .query_row("SELECT id FROM projects LIMIT 1", [], |row| row.get(0))
            .expect("project");
        // Узел нужен только как владелец аренды: считаются строки `attempts`, не узлы.
        conn.execute(
            "INSERT INTO nodes (project_id, depth, seq, path, kind, title, status, priority,
                                weight, created_at, updated_at)
             VALUES (?1, 1, 1, '1', 'task', 'узел', 'idea', 'medium', 1.0, ?2, ?2)",
            rusqlite::params![project_id, crate::db::now_iso()],
        )
        .expect("node");
        let node_id = conn.last_insert_rowid();

        let insert = |no: i64, reason: Option<&str>, started: &str, ended: Option<&str>| {
            conn.execute(
                "INSERT INTO attempts (node_id, attempt_no, holder, token, ttl_seconds,
                                       started_at, expires_at, ended_at, end_reason)
                 VALUES (?1, ?2, 'тест', ?3, 3600, ?4, ?4, ?5, ?6)",
                rusqlite::params![node_id, no, format!("token-{no}"), started, ended, reason],
            )
            .expect("attempt");
        };
        let t = "2026-01-01T10:00:00Z";
        insert(1, Some("completed"), t, Some(t));
        insert(2, Some("released"), t, Some(t));
        insert(3, Some("completed"), t, Some(t));
        insert(4, Some("expired"), t, Some(t));
        // Живая аренда в знаменатель не входит: она ещё не закончилась.
        insert(5, None, t, None);

        let report = report(&path, "2025-01-01T00:00:00Z", false).expect("report");
        let leases = report.leases.expect("аренды в отчёте");
        assert_eq!(leases.expired_in_window, 1);
        assert_eq!(
            leases.expired_share.map(|value| value.round()),
            Some(25.0),
            "доля считается от закрытых: {leases:?}"
        );

        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Аренда, взятая до окна и истёкшая внутри него, входит в окно.
    ///
    /// Подсчёт по `started_at` терял ровно те аренды, из-за которых вопрос и задан: длинную
    /// работу начали раньше, она истекла позже, и в отчёте её не было.
    #[test]
    fn a_lease_that_expired_inside_the_window_counts_even_if_it_started_earlier() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-metrics-window-{nanos}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("tasq.db");
        crate::db::init_at(&path, "WIN", "Окно").expect("init");

        let conn = crate::db::open(&path).expect("open");
        let project_id: i64 = conn
            .query_row("SELECT id FROM projects LIMIT 1", [], |row| row.get(0))
            .expect("project");
        conn.execute(
            "INSERT INTO nodes (project_id, depth, seq, path, kind, title, status, priority,
                                weight, created_at, updated_at)
             VALUES (?1, 1, 1, '1', 'task', 'узел', 'idea', 'medium', 1.0, ?2, ?2)",
            rusqlite::params![project_id, crate::db::now_iso()],
        )
        .expect("node");
        let node_id = conn.last_insert_rowid();
        // Начата 1 января, истекла 5 января; окно — с 4 января.
        conn.execute(
            "INSERT INTO attempts (node_id, attempt_no, holder, token, ttl_seconds,
                                   started_at, expires_at, ended_at, end_reason)
             VALUES (?1, 1, 'тест', 'token-w', 3600,
                     '2026-01-01T10:00:00Z', '2026-01-05T10:00:00Z', '2026-01-05T10:00:00Z', 'expired')",
            rusqlite::params![node_id],
        )
        .expect("attempt");

        let report = report(&path, "2026-01-04T00:00:00Z", false).expect("report");
        assert_eq!(
            report.leases.expect("аренды").expired_in_window,
            1,
            "окно считается по моменту истечения"
        );

        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
