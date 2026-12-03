//! MCP-сервер: JSON-RPC поверх stdio и каталог инструментов (spec §13).
//!
//! Сервер поднимается командой `tasq mcp [--profile …]`. Он не открывает сокетов и не ходит
//! в сеть: единственный вход — stdin, единственный выход — stdout, диагностика — stderr.

pub mod http;
pub mod profile;
pub mod resources;
pub mod rpc;
pub mod tools;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::project;

use profile::Profile;

/// Периодический сброс журнала на диск в отдельном потоке.
///
/// `synchronous = NORMAL` в WAL-режиме означает: коммит не делает fsync, и до checkpoint
/// данные лежат в кэше страниц. Пока не сбросить их, они пропадут при отключении питания —
/// независимо от того, сколько времени прошло. Поток закрывает это окно интервалом.
///
/// Сброс — `PASSIVE`: он копирует кадры и синхронизирует базу, но читателя не ждёт и не
/// отказывает. Усечение файла — отдельный редкий шаг внутри `db::checkpoint` (только когда
/// журнал дорос до потолка): `TRUNCATE` ждёт освобождения читателей, а на базе с сотней
/// агентов это значило бы «стоять в ожидании каждый тик».
///
/// Своё соединение к тому же файлу, а не общий `Connection`: rusqlite не `Sync`, и делить
/// его между потоками пришлось бы под мьютексом, который блокировал бы обработку вызовов.
/// Решение «пора предупреждать», отдельно от потока: его проверяет тест, а не время.
///
/// Сброс считается застрявшим, если кадры остаются неперелитыми несколько тиков подряд.
/// Предупреждение печатается один раз на эпизод, иначе stderr превращается в поток
/// одинаковых строк, и его перестают читать.
#[derive(Default)]
struct Stall {
    silent_ticks: u32,
    warned: bool,
}

impl Stall {
    /// Порог тиков до первого предупреждения: короткая заминка на чужой транзакции —
    /// норма, длинная означает, что окно потерь растёт.
    const TICKS_BEFORE_WARNING: u32 = 3;

    fn observe(&mut self, pending: i64) -> Option<&'static str> {
        if pending == 0 {
            self.silent_ticks = 0;
            self.warned = false;
            return None;
        }
        self.silent_ticks += 1;
        if self.silent_ticks >= Self::TICKS_BEFORE_WARNING && !self.warned {
            self.warned = true;
            return Some(
                "tasq mcp: journal is not being emptied: a read transaction pins an older \
                 snapshot, so the newest frames stay in the journal until it finishes",
            );
        }
        None
    }
}

struct Flusher {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Flusher {
    /// `interval` — максимум, сколько данные могут пролежать незаписанными.
    fn start(db_path: PathBuf, interval: Duration) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("tasq-flush".to_string())
            .spawn(move || {
                let conn = match crate::db::open_light(&db_path) {
                    Ok(conn) => conn,
                    Err(err) => {
                        eprintln!("tasq mcp: flusher disabled ({err})");
                        return;
                    }
                };
                // Спим короткими кусками, чтобы остановка не ждала целый интервал.
                let slice = Duration::from_millis(200);
                let mut waited = Duration::ZERO;
                let mut stall = Stall::default();
                while !flag.load(Ordering::Relaxed) {
                    std::thread::sleep(slice);
                    waited += slice;
                    if waited < interval {
                        continue;
                    }
                    waited = Duration::ZERO;
                    match crate::db::checkpoint(&conn) {
                        Ok(pending) => {
                            if let Some(warning) = stall.observe(pending) {
                                eprintln!("{warning}");
                            }
                        }
                        Err(err) => eprintln!("tasq mcp: checkpoint failed: {err}"),
                    }
                }
            })
            .ok();
        Flusher { stop, handle }
    }
}

impl Drop for Flusher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Сервер с выбранным профилем.
///
/// База открывается при старте, но её отсутствие **не** мешает серверу подняться: клиент
/// должен получить подключение и каталог инструментов, а не «connection closed» без причины.
/// Внятный отказ приходит на сам вызов инструмента, и `tasq_init` умеет создать базу
/// прямо из сессии.
pub struct Server {
    /// Открытая база и проект; `None` — базы нет, см. `unavailable`.
    context: Option<tools::Context>,
    /// Почему база не открыта: код и текст ошибки для ответа на вызов.
    unavailable: Option<(String, String)>,
    cwd: PathBuf,
    profile: Profile,
    /// Сколько вызовов инструментов обслужено — используется в тестах и `doctor`.
    pub calls: usize,
}

impl Server {
    /// Пытается открыть базу и проект; `db` — явный путь, иначе поиск `.tasq/tasq.db` вверх.
    /// Неудача запоминается, а не возвращается: сервер обязан ответить на рукопожатие.
    pub fn open(
        cwd: &std::path::Path,
        db: Option<&std::path::Path>,
        profile: Profile,
        project_key: Option<&str>,
    ) -> Result<Self> {
        let (context, unavailable) = match Self::connect(cwd, db, project_key) {
            Ok(context) => (Some(context), None),
            Err(err) => (None, Some((err.code().to_string(), err.to_string()))),
        };
        Ok(Server {
            context,
            unavailable,
            cwd: cwd.to_path_buf(),
            profile,
            calls: 0,
        })
    }

    fn connect(
        cwd: &std::path::Path,
        db: Option<&std::path::Path>,
        project_key: Option<&str>,
    ) -> Result<tools::Context> {
        let db_path = crate::db::discover(cwd, db)?;
        let conn = crate::db::open_checked(&db_path)?;
        // Сессия может открыться БЕЗ активного проекта: он выбирается явно
        // (`project_select` или аргумент `project` у вызова). Отказ по неверному ключу
        // остаётся отказом — молча подставлять другой проект нельзя.
        let active = match project::select(&conn, project_key) {
            Ok(project) => Some(project),
            Err(err @ (Error::ProjectRequired { .. } | Error::NoProject)) => {
                let _ = err;
                None
            }
            Err(err) => return Err(err),
        };
        // Сессия заводится при открытии базы: у каждого MCP-процесса своя, и именно она
        // различает три параллельных «hermes» с одинаковым holder.
        let session = crate::session::new_id()?;
        crate::session::ensure(&conn, &session, "mcp")?;
        Ok(tools::Context {
            conn,
            active,
            db_path,
            cwd: cwd.to_path_buf(),
            session,
        })
    }

    /// Ключ активного проекта сессии (если выбран).
    pub fn project_key(&self) -> Option<&str> {
        self.context
            .as_ref()
            .and_then(|context| context.active.as_ref())
            .map(|project| project.key.as_str())
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Путь к базе, если она открыта.
    pub fn db_path(&self) -> Option<&std::path::Path> {
        self.context
            .as_ref()
            .map(|context| context.db_path.as_path())
    }

    /// Каталог инструментов для текущего профиля.
    pub fn catalogue(&self) -> Vec<Value> {
        self.profile
            .tools()
            .iter()
            .filter_map(|name| tools::definition(name))
            .collect()
    }

    /// Отказ «база не открыта» в том же формате, что и доменные ошибки инструментов.
    fn no_database(&self, err: &(String, String)) -> Value {
        json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(&json!({
                    "code": err.0,
                    "message": err.1,
                    "hint": format!(
                        "no database from {} upward; call tasq_init to create one here, or pass --db / set TASQ_DB",
                        self.cwd.display()
                    ),
                }))
                .unwrap_or_default(),
            }],
            "isError": true,
        })
    }

    /// Вызов инструмента с проверкой профиля.
    pub fn call(&mut self, name: &str, arguments: &Value) -> Value {
        // Порядок важен: сперва «такого инструмента нет», потом «он не в этом профиле».
        // Иначе опечатка в имени выглядит как ограничение профиля и уводит в сторону.
        if tools::definition(name).is_none() {
            return json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&json!({
                        "code": "UNKNOWN_TOOL",
                        "message": format!("unknown tool {name}"),
                        "hint": "call tools/list to see the catalogue",
                    }))
                    .unwrap_or_default(),
                }],
                "isError": true,
            });
        }
        if !self.profile.allows(name) {
            let err = Error::InvalidValue {
                field: "tool".to_string(),
                value: format!(
                    "{name} is not available in profile {}",
                    self.profile.as_str()
                ),
            };
            return json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&json!({
                        "code": "TOOL_NOT_IN_PROFILE",
                        "message": err.to_string(),
                        "hint": "run the server with --profile full",
                    }))
                    .unwrap_or_default(),
                }],
                "isError": true,
            });
        }

        // Базы нет: `tasq_init` создаёт её здесь же, остальные вызовы получают отказ с кодом.
        if self.context.is_none() {
            if name != "tasq_init" {
                let err = self.unavailable.clone().unwrap_or_else(|| {
                    let err = Error::DbNotFound(self.cwd.display().to_string());
                    (err.code().to_string(), err.to_string())
                });
                return self.no_database(&err);
            }
            let key = arguments
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("TASQ");
            let project_name = arguments.get("name").and_then(Value::as_str).unwrap_or(key);
            match crate::db::init(&self.cwd, key, project_name).and_then(|outcome| {
                let db_path = PathBuf::from(&outcome.db_path);
                let conn = crate::db::open_checked(&db_path)?;
                // `tasq_init` только что зарегистрировал проект: «любой проект» здесь —
                // часть операции, а не подстановка по умолчанию.
                let project = project::first_project(&conn)?;
                Ok(tools::Context {
                    conn,
                    active: Some(project),
                    db_path,
                    cwd: self.cwd.clone(),
                    // Идентификатор сессии переживает смену проекта: это та же сессия, просто
                    // работает в другом месте.
                    session: self
                        .context
                        .as_ref()
                        .map(|context| context.session.clone())
                        .unwrap_or_else(|| crate::session::new_id().unwrap_or_default()),
                })
            }) {
                Ok(context) => {
                    self.context = Some(context);
                    self.unavailable = None;
                }
                Err(err) => {
                    let code = err.code().to_string();
                    let message = err.to_string();
                    return self.no_database(&(code, message));
                }
            }
        }

        self.calls += 1;
        let context = self.context.as_mut().expect("база открыта выше");
        // Контекст живёт в сессии: `project_select` меняет `ctx.project`, и следующий
        // вызов инструмента обязан его видеть.
        tools::call(context, name, arguments)
    }
}

impl rpc::Handler for Server {
    fn initialize(&mut self) -> Value {
        json!({
            "protocolVersion": rpc::PROTOCOL_VERSION,
            // `resources` объявлены наравне с `tools`: клиент, не умеющий их, просто не спросит,
            // а умеющий узнает о процедуре из `resources/list` — без правки промпта сессии.
            "capabilities": {
                "tools": {"listChanged": false},
                "resources": {"subscribe": false, "listChanged": false},
            },
            "serverInfo": {
                "name": "tasq",
                "version": crate::VERSION,
                "profile": self.profile.as_str(),
            },
        })
    }

    fn list_tools(&mut self) -> Value {
        json!({"tools": self.catalogue()})
    }

    fn call_tool(&mut self, name: &str, arguments: &Value) -> Value {
        self.call(name, arguments)
    }

    fn list_resources(&mut self) -> Value {
        resources::list()
    }

    fn read_resource(&mut self, uri: &str) -> rpc::Response {
        match resources::by_uri(uri) {
            Some(resource) => rpc::Response::Ok(resources::read(resource)),
            None => rpc::Response::Err(rpc::INVALID_PARAMS, format!("unknown resource {uri}")),
        }
    }
}

/// Запускает сервер на stdin/stdout.
/// Всё, что нужно обоим транспортам: сервер, сброс журнала и две строки в stderr.
///
/// Вынесено, потому что HTTP отличается от stdio ровно циклом чтения: профиль, проект, сессия,
/// поток сброса и диагностика обязаны совпадать, иначе поведение инструментов начнёт зависеть от
/// транспорта — а этого не должно быть видно ни одному клиенту.
fn startup(
    cwd: &std::path::Path,
    db: Option<&std::path::Path>,
    profile: Profile,
    project_key: Option<&str>,
    flush: Option<Duration>,
) -> Result<(Server, Option<Flusher>)> {
    let server = Server::open(cwd, db, profile, project_key)?;
    let flusher = match (flush, server.context.as_ref()) {
        (Some(interval), Some(context)) if !interval.is_zero() => {
            Some(Flusher::start(context.db_path.clone(), interval))
        }
        _ => None,
    };
    if let Some(key) = server.project_key() {
        eprintln!("tasq mcp: project {key}");
    }
    match server.db_path() {
        Some(path) => eprintln!(
            "tasq mcp: profile {}, {} tool(s), database {}",
            profile.as_str(),
            server.catalogue().len(),
            path.display()
        ),
        None => eprintln!(
            "tasq mcp: profile {}, {} tool(s), no database yet (tasq_init will create one)",
            profile.as_str(),
            server.catalogue().len()
        ),
    }
    Ok((server, flusher))
}

/// HTTP-транспорт: только loopback и только по явному флагу (`src/mcp/http.rs`).
pub fn serve_http(
    cwd: &std::path::Path,
    db: Option<&std::path::Path>,
    profile: Profile,
    project_key: Option<&str>,
    flush: Option<Duration>,
    addr: &str,
) -> Result<()> {
    let (mut server, _flusher) = startup(cwd, db, profile, project_key, flush)?;
    // Порт держит процесс, а не программа: `exec` его сохраняет, поэтому обновление не рвёт
    // соединения клиентов.
    let mut registration = crate::runtime::Registration::start(
        crate::runtime::Registry::default(),
        crate::runtime::Role::Serve,
        false,
    );
    if let Some(key) = server.project_key() {
        registration.note_project(key);
    }
    let _reload = crate::runtime::watch_reload(registration.entry().restarts);
    http::serve(&mut server, addr)
}

pub fn serve(
    cwd: &std::path::Path,
    db: Option<&std::path::Path>,
    profile: Profile,
    project_key: Option<&str>,
    flush: Option<Duration>,
) -> Result<usize> {
    let mut server = Server::open(cwd, db, profile, project_key)?;

    // Запись о себе и сторож `SIGUSR2`: `tasq bin_up` находит сервер по ней и по `/proc`, а сторож
    // заменяет образ, сохраняя `stdin`/`stdout`. Без этого MCP после обновления продолжает
    // отвечать старым кодом — ровно так однажды сутки отвечал удалённый бинарь.
    let mut registration = crate::runtime::Registration::start(
        crate::runtime::Registry::default(),
        crate::runtime::Role::Mcp,
        false,
    );
    if let Some(key) = server.project_key() {
        registration.note_project(key);
    }
    let _reload = crate::runtime::watch_reload(registration.entry().restarts);

    // Сброс журнала по времени: пока сервер жив, данные не должны висеть в кэше
    // страниц дольше интервала, иначе отключение питания съест не «последнюю секунду»,
    // а всю сессию.
    let _flusher = match (flush, server.context.as_ref()) {
        (Some(interval), Some(context)) if !interval.is_zero() => {
            Some(Flusher::start(context.db_path.clone(), interval))
        }
        _ => None,
    };
    if let Some(key) = server.project_key() {
        eprintln!("tasq mcp: project {key}");
    }
    match server.db_path() {
        Some(path) => eprintln!(
            "tasq mcp: profile {}, {} tool(s), database {}",
            profile.as_str(),
            server.catalogue().len(),
            path.display()
        ),
        None => eprintln!(
            "tasq mcp: profile {}, {} tool(s), no database yet (tasq_init will create one)",
            profile.as_str(),
            server.catalogue().len()
        ),
    }
    Ok(rpc::serve(&mut server)?)
}

#[cfg(test)]
mod tests {
    use super::Stall;

    /// Заминка на один-два тика — норма и повод молчать.
    #[test]
    fn short_stall_is_silent() {
        let mut stall = Stall::default();
        assert_eq!(stall.observe(11), None);
        assert_eq!(stall.observe(11), None);
    }

    /// Третий тик подряд с неперелитыми кадрами — предупреждение.
    #[test]
    fn a_long_stall_warns_once() {
        let mut stall = Stall::default();
        assert_eq!(stall.observe(11), None);
        assert_eq!(stall.observe(11), None);
        let warning = stall.observe(11).expect("третий тик предупреждает");
        // Проверяется смысл, а не вся строка: предупреждение объясняет, что кадры остались в
        // журнале из-за занятого снимка, и это должно быть видно из текста.
        assert!(
            warning.contains("journal is not being emptied")
                && warning.contains("read transaction"),
            "{warning}"
        );
        // Второй раз то же самое не печатается: иначе поток строк, который не читают.
        assert_eq!(stall.observe(11), None);
        assert_eq!(stall.observe(11), None);
    }

    /// Успешный сброс сбрасывает счётчик: предупреждение должно прозвучать снова,
    /// если застревание повторится.
    #[test]
    fn a_successful_flush_rearms_the_warning() {
        let mut stall = Stall::default();
        stall.observe(11);
        stall.observe(11);
        assert!(stall.observe(11).is_some());
        assert_eq!(stall.observe(0), None, "сброс прошёл");
        assert_eq!(stall.observe(11), None, "счёт тиков начат заново");
        assert_eq!(stall.observe(11), None);
        assert!(
            stall.observe(11).is_some(),
            "новый эпизод предупреждает снова"
        );
    }
}
