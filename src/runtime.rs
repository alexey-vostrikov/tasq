//! Что сейчас запущено и на какой версии — и перезапуск процесса на новый бинарь.
//!
//! Зачем реестр файлами, а не памятью. `bin_up` — ОТДЕЛЬНАЯ команда: она запускается, чтобы
//! обновить чужие процессы, и о них знает только система. `/proc` отвечает на «какой pid и какой
//! файл он исполняет», но не отвечает на два вопроса, которые нужны для отчёта: какую ВЕРСИЮ
//! процесс считает своей (файл на диске к этому моменту уже заменён, и по нему версию не узнать) и
//! удалось ли ему восстановить состояние после перезапуска. Оба ответа процесс пишет сам — в файл
//! в `XDG_RUNTIME_DIR`, который исчезает при выходе и переживает `exec`.
//!
//! Почему `exec`, а не «выйти и запуститься заново». Запуск заново — это новый pid, а вместе с ним
//! разорванные каналы: у MCP-сервера `stdin`/`stdout` — единственная связь с клиентом, и новый
//! процесс их не получит. `exec` заменяет образ программы, сохраняя pid и все открытые дескрипторы,
//! поэтому клиент не замечает обновления, а TUI встаёт на то же место.

use std::fs;
use std::path::{Path, PathBuf};

/// Кто именно работает: от этого зависит, что перезапуск обязан сохранить.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Экран: состояние — проект, вид, курсор, фильтры; терять его нельзя.
    Tui,
    /// MCP-сервер: состояния нет, но есть дескрипторы, и они обязаны выжить.
    Mcp,
    /// HTTP-сервер: то же, что MCP, плюс занятый порт — его держит процесс, а не программа.
    Serve,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Tui => "tui",
            Role::Mcp => "mcp",
            Role::Serve => "serve",
        }
    }
}

/// Что процесс о себе рассказывает. Пишется при старте и обновляется при смене узла.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub pid: u32,
    pub version: String,
    pub role: Role,
    /// Сколько раз процесс перезапускался на новый бинарь. Ноль у запущенного руками.
    pub restarts: u32,
    /// Восстановил ли он состояние при последнем перезапуске. `None` — перезапуска не было.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed: Option<bool>,
    /// Когда стартовал: отличает «тот самый процесс» от нового с тем же pid.
    pub started_at: String,
    /// Проект и вид доски — чтобы отчёт говорил, что именно человек не потерял.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
}

/// Каталог реестра. Явный объект, а не функция от переменных среды: тесты заводят свой каталог, и
/// подменять окружение на процесс им не нужно — иначе тесты влияли бы друг на друга.
#[derive(Debug, Clone)]
pub struct Registry {
    dir: PathBuf,
}

impl Default for Registry {
    fn default() -> Self {
        Self { dir: default_dir() }
    }
}

impl Registry {
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn entry_path(&self, pid: u32) -> PathBuf {
        self.dir.join(format!("{pid}.json"))
    }

    /// Куда положить файл состояния при перезапуске: рядом с реестром, именем по pid.
    pub fn resume_path(&self, pid: u32) -> PathBuf {
        self.dir.join(format!("resume-{pid}.json"))
    }

    fn write(&self, entry: &Entry) {
        let path = self.entry_path(entry.pid);
        let _ = fs::create_dir_all(&self.dir);
        if let Ok(text) = serde_json::to_string(entry) {
            let _ = fs::write(path, text);
        }
    }

    /// Запись по pid, если она есть и относится к живому процессу.
    pub fn read(&self, pid: u32) -> Option<Entry> {
        let text = fs::read_to_string(self.entry_path(pid)).ok()?;
        let entry: Entry = serde_json::from_str(&text).ok()?;
        // Файл мог остаться от прошлой загрузки машины или от pid, который система уже отдала
        // другой программе. Проверка «процесс жив» дешёвая, а цена ошибки — отчёт о чужой версии.
        if !alive(pid) {
            return None;
        }
        Some(entry)
    }

    /// Все записи, у которых процесс ещё жив.
    pub fn entries(&self) -> Vec<Entry> {
        let mut found = Vec::new();
        let Ok(list) = fs::read_dir(&self.dir) else {
            return found;
        };
        for item in list.flatten() {
            let name = item.file_name();
            let Some(stem) = name.to_str().and_then(|text| text.strip_suffix(".json")) else {
                continue;
            };
            let Ok(pid) = stem.parse::<u32>() else {
                continue;
            };
            if let Some(entry) = self.read(pid) {
                found.push(entry);
            }
        }
        found.sort_by_key(|entry| entry.pid);
        found
    }
}

/// Каталог по умолчанию: `TASQ_RUNTIME_DIR`, иначе `XDG_RUNTIME_DIR`, иначе временный.
///
/// Именно каталог времени выполнения, а не данных: записи — про живые процессы, и после
/// перезагрузки они не просто бесполезны, а вредны — показывали бы версии процессов, которых нет.
fn default_dir() -> PathBuf {
    if let Ok(path) = std::env::var("TASQ_RUNTIME_DIR") {
        return PathBuf::from(path);
    }
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(base) => PathBuf::from(base).join("tasq-run"),
        Err(_) => std::env::temp_dir().join(format!("tasq-run-{}", user_id())),
    }
}

/// Идентификатор пользователя — он же владелец каталога и признак «своих» процессов.
pub fn user_id() -> u32 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self")
        .map(|meta| meta.uid())
        .unwrap_or(0)
}

/// Запись реестра, которую процесс держит, пока жив.
///
/// `Drop` удаляет файл: без этого отчёт `bin_up` показывал бы завершившиеся процессы как живые —
/// pid переиспользуется, и «версия 0.11.7» относилась бы к чужой программе.
pub struct Registration {
    registry: Registry,
    entry: Entry,
}

impl Registration {
    /// Заводит запись; удаление — в `Drop`.
    ///
    /// `restarts` приходит из окружения: его ставит процесс, который делает `exec`, и так счётчик
    /// переживает замену образа. Отказ записи не роняет экран — реестр нужен `bin_up`, а не
    /// человеку за доской.
    pub fn start(registry: Registry, role: Role, resumed: bool) -> Self {
        let restarts = std::env::var("TASQ_RESTARTS")
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(0);
        // Признак «место восстановлено» приходит от вызывающего, а не выводится из наличия
        // `TASQ_RESUME`: переменная может быть, а файл — нет, и тогда экран открылся бы с начала,
        // а отчёт утверждал бы, что человек ничего не потерял.
        let resumed = resumed.then_some(true);
        let entry = Entry {
            pid: std::process::id(),
            version: crate::VERSION.to_string(),
            role,
            restarts,
            resumed,
            started_at: crate::db::now_iso(),
            project: None,
            view: None,
        };
        registry.write(&entry);
        Self { registry, entry }
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn entry(&self) -> &Entry {
        &self.entry
    }

    /// Только проект — для серверов, у которых вида доски нет.
    pub fn note_project(&mut self, project: &str) {
        if self.entry.project.as_deref() == Some(project) {
            return;
        }
        self.entry.project = Some(project.to_string());
        self.registry.write(&self.entry);
    }

    /// Что показать в отчёте: проект и вид доски. Перезапись только при изменении: файл пишется на
    /// каждом движении курсора, а это лишняя запись на диск без нового смысла.
    pub fn note_view(&mut self, project: &str, view: &str) {
        if self.entry.project.as_deref() == Some(project)
            && self.entry.view.as_deref() == Some(view)
        {
            return;
        }
        self.entry.project = Some(project.to_string());
        self.entry.view = Some(view.to_string());
        self.registry.write(&self.entry);
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.registry.entry_path(self.entry.pid));
    }
}

/// Жив ли процесс: каталог в `/proc` есть, пока процесс существует.
fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Процесс `tasq` этого пользователя, найденный в `/proc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    pub pid: u32,
    /// Путь, с которого процесс запущен. У заменённого файла — без пометки ` (deleted)`.
    pub exe: PathBuf,
    /// Файл на диске заменён: процесс исполняет уже не то, что лежит по этому пути.
    pub replaced: bool,
    /// Версия из реестра. `None` — процесс её не писал (запущен не нашим кодом или реестр убран).
    pub version: Option<String>,
    pub role: Option<Role>,
    pub restarts: u32,
}

/// Все процессы `tasq` этого пользователя.
pub fn live(registry: &Registry) -> Vec<Live> {
    let mut found = scan_proc(Path::new("/proc"), user_id(), "tasq");
    // Версии и роли берутся из реестра: у заменённого файла версию с диска не прочитать, а
    // запись процесса говорит, что он о себе думает.
    for process in &mut found {
        if let Some(entry) = registry.read(process.pid) {
            process.version = Some(entry.version);
            process.role = Some(entry.role);
            process.restarts = entry.restarts;
        }
    }
    found
}

/// Разбор `/proc`: свои процессы с нужным именем файла.
///
/// `root` — параметр, а не константа, чтобы проверять разбор на подготовленном каталоге: настоящий
/// `/proc` в тестах не подделать, а логика «чей процесс и как он называется» — самая ошибкоопасная
/// часть.
pub fn scan_proc(root: &Path, uid: u32, name: &str) -> Vec<Live> {
    use std::os::unix::fs::MetadataExt;

    let mut found = Vec::new();
    let Ok(list) = fs::read_dir(root) else {
        return found;
    };
    for item in list.flatten() {
        let Some(pid) = item.file_name().to_str().and_then(|text| text.parse().ok()) else {
            continue;
        };
        // Владелец каталога процесса — это и есть владелец процесса; читать `status` дороже и
        // требует разбора текста ради того же числа.
        let Ok(meta) = fs::metadata(item.path()) else {
            continue;
        };
        if meta.uid() != uid {
            continue;
        }
        let Ok(target) = fs::read_link(item.path().join("exe")) else {
            continue;
        };
        let (exe, replaced) = split_deleted(&target);
        let matches = exe
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value == name);
        if !matches {
            continue;
        }
        found.push(Live {
            pid,
            exe,
            replaced,
            version: None,
            role: None,
            restarts: 0,
        });
    }
    found.sort_by_key(|process| process.pid);
    found
}

/// Отделяет пометку ` (deleted)`, которую ядро приписывает ссылке на заменённый файл.
///
/// Это и есть проверка «бинарь обновился»: ядро показывает пометку ровно тогда, когда файл по
/// этому пути больше не тот, что исполняется. Сравнивать хеши значило бы читать десяток мегабайт
/// на каждый перезапуск ради ответа, который ядро уже дало.
pub fn split_deleted(link: &Path) -> (PathBuf, bool) {
    let text = link.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(rest) => (PathBuf::from(rest), true),
        None => (link.to_path_buf(), false),
    }
}

/// Нужен ли перезапуск: файл на диске отличается от исполняемого.
///
/// `None` — перезапускать нечего: либо файл не менялся, либо нового файла нет (удалили бинарь без
/// замены — тогда `exec` провалился бы, и лучше сказать об этом, чем пытаться).
pub fn replacement() -> Option<PathBuf> {
    let link = fs::read_link("/proc/self/exe").ok()?;
    let (path, replaced) = split_deleted(&link);
    if !replaced || !path.exists() {
        return None;
    }
    Some(path)
}

/// Заменяет образ процесса новым бинарём. При успехе не возвращается.
///
/// Вызывающий обязан сначала вернуть терминал в нормальное состояние: `exec` не запускает
/// деструкторы, и захваченная мышь осталась бы захваченной уже в новом процессе.
pub fn exec_new(path: &Path, resume: Option<&Path>, restarts: u32) -> std::io::Error {
    use std::os::unix::process::CommandExt;

    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut command = std::process::Command::new(path);
    command.args(args);
    command.env("TASQ_RESTARTS", restarts.to_string());
    if let Some(file) = resume {
        command.env("TASQ_RESUME", file);
    }
    command.exec()
}

/// Файл состояния, который передаётся новому процессу при перезапуске экрана.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ScreenState {
    pub project: String,
    pub view: String,
    pub mode: String,
    /// Узел под курсором: адрес, а не номер строки — после перечитывания строки переезжают.
    #[serde(default)]
    pub node: Option<String>,
    pub hide_done: bool,
    pub show_archived: bool,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub theme: Option<String>,
    pub list_scroll: usize,
    pub card_scroll: usize,
    pub detail_scroll: usize,
    #[serde(default)]
    pub column_scroll: Vec<usize>,
    pub restarts: u32,
}

impl ScreenState {
    /// Читает файл состояния. Битый или чужой — «состояния нет»: экран открывается как обычно, а
    /// не падает на старте. Перезапуск не должен стоить человеку работы даже тогда, когда файл не
    /// доехал.
    pub fn read(path: &Path) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        // Файл одноразовый: второй запуск с тем же путём не должен вставать на старое место.
        let _ = fs::remove_file(path);
        serde_json::from_str(&text).ok()
    }

    /// Путь из окружения — тот, что поставил прежний процесс перед `exec`.
    pub fn from_env() -> Option<PathBuf> {
        std::env::var_os("TASQ_RESUME").map(PathBuf::from)
    }

    /// Кладёт состояние рядом с реестром и возвращает путь для `TASQ_RESUME`.
    pub fn save(&self, registry: &Registry) -> Option<PathBuf> {
        let path = registry.resume_path(std::process::id());
        let _ = fs::create_dir_all(registry.dir());
        let text = serde_json::to_string(self).ok()?;
        fs::write(&path, text).ok()?;
        Some(path)
    }
}

/// Следит за `SIGUSR2` и заменяет образ процесса, когда на диске появился новый бинарь.
///
/// Отдельным потоком, а не проверкой в цикле: MCP-сервер блокируется на чтении `stdin`, и
/// проверять сигнал ему негде. Поток ничего не печатает и держит только флаг — печатать из
/// обработчика сигнала нельзя, а `exec` возврата не даёт.
pub fn watch_reload(restarts: u32) -> Option<std::thread::JoinHandle<()>> {
    let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGUSR2]).ok()?;
    Some(std::thread::spawn(move || {
        for _ in signals.forever() {
            // Файл тот же — перезапускать нечего. Молча: сервер не может сказать человеку
            // «уже новый», а в отчёт это попадает по записи реестра.
            let Some(binary) = replacement() else {
                continue;
            };
            let error = exec_new(&binary, None, restarts.saturating_add(1));
            eprintln!(
                "tasq: перезапуск на {} не удался: {error}",
                binary.display()
            );
        }
    }))
}

/// Что стало с одним процессом.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case", tag = "verdict")]
pub enum Verdict {
    /// Файл на диске тот же, что исполняется: перезапускать нечего, сигнал не посылали.
    AlreadyNew,
    /// Ответил на `SIGUSR2`, поднялся на новом образе и написал, что место сохранил.
    Restarted,
    /// Ответил, но место восстановить не удалось: процесс жив, состояние потеряно.
    RestartedWithoutState,
    /// Процесс не пишет реестр — значит, собран до появления `SIGUSR2`.
    ///
    /// Сигнал такому не посылается: по умолчанию `SIGUSR2` ЗАВЕРШАЕТ процесс, и «обновление»
    /// превратилось бы в тихое убийство чужой работы. Такие процессы обновляются руками.
    Unsupported,
    /// Не ответил: процесс завершился или не поднялся за отведённое время.
    Failed { reason: String },
}

/// Итог по одному процессу — строка отчёта.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Outcome {
    pub pid: u32,
    /// Счётчик перезапусков на момент сигнала: по его росту видно, что образ действительно
    /// подменился, а не что мы прочитали прежнюю запись.
    pub restarts_before: u32,
    pub role: Option<Role>,
    /// Версия, которую процесс считал своей до сигнала.
    pub version_before: Option<String>,
    /// Версия после — из обновлённой записи реестра.
    pub version_after: Option<String>,
    pub verdict: Verdict,
    /// Что именно человек не потерял: проект и вид доски.
    pub project: Option<String>,
    pub view: Option<String>,
}

/// Отчёт `tasq bin_up`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Upgrade {
    /// Версия установленного бинаря — та, на которую перезапускали.
    pub installed: String,
    pub targets: Vec<Outcome>,
}

impl Upgrade {
    pub fn restarted(&self) -> usize {
        self.targets
            .iter()
            .filter(|item| {
                matches!(
                    item.verdict,
                    Verdict::Restarted | Verdict::RestartedWithoutState
                )
            })
            .count()
    }

    pub fn already(&self) -> usize {
        self.targets
            .iter()
            .filter(|item| item.verdict == Verdict::AlreadyNew)
            .count()
    }

    pub fn unsupported(&self) -> usize {
        self.targets
            .iter()
            .filter(|item| item.verdict == Verdict::Unsupported)
            .count()
    }

    pub fn failed(&self) -> usize {
        self.targets
            .iter()
            .filter(|item| matches!(item.verdict, Verdict::Failed { .. }))
            .count()
    }

    /// Человеческий отчёт: по строке на процесс и итог.
    ///
    /// Числа в первой строке и в итоге считаются из одного списка: два счётчика разошлись бы
    /// ровно так же, как расходятся любые два счётчика.
    pub fn text(&self) -> String {
        let mut out = format!(
            "найдено процессов tasq: {} (пользователь {}, бинарь на диске {})\n",
            self.targets.len(),
            user_id(),
            self.installed
        );
        for item in &self.targets {
            let role = item.role.map(Role::as_str).unwrap_or("?");
            let before = item
                .version_before
                .as_deref()
                .unwrap_or("версия неизвестна");
            let after = item.version_after.as_deref().unwrap_or("-");
            let verdict = match &item.verdict {
                Verdict::AlreadyNew => "уже новый, сигнал не посылался".to_string(),
                Verdict::Restarted => match item.role {
                    Some(Role::Tui) => match (&item.project, &item.view) {
                        (Some(project), Some(view)) => {
                            format!("перезапущен, место сохранено ({project}, {view})")
                        }
                        _ => "перезапущен, место сохранено".to_string(),
                    },
                    // У сервера нет ни курсора, ни вида: сохранять ему нечего, но дескрипторы
                    // (stdin/stdout или порт) переживают `exec`, и клиент не замечает подмены.
                    _ => "перезапущен, дескрипторы сохранены".to_string(),
                },
                Verdict::RestartedWithoutState => "перезапущен, место НЕ восстановлено".to_string(),
                Verdict::Unsupported => {
                    "не поддерживает перезапуск (нет записи реестра): завершите вручную".to_string()
                }
                Verdict::Failed { reason } => format!("не перезапустился: {reason}"),
            };
            out.push_str(&format!(
                "  {:>7}  {:<5}  {before} -> {after}  {verdict}\n",
                item.pid, role
            ));
        }
        out.push_str(&format!(
            "перезапущено: {}, уже новых: {}, не поддерживают: {}, не удалось: {}",
            self.restarted(),
            self.already(),
            self.unsupported(),
            self.failed()
        ));
        out
    }
}

/// Просит все свои процессы `tasq` перезапуститься на установленный бинарь и собирает отчёт.
///
/// Сигнал посылается системной утилитой `kill`, а не системным вызовом: в проекте
/// `unsafe_code = "forbid"`, а `kill(2)` доступен только через FFI. Утилита делает ровно то же
/// самое и говорит об отказе кодом возврата.
///
/// `wait` — сколько ждать ответа одного процесса. Ждём опросом записи реестра: перезапущенный
/// процесс пишет новую версию и счётчик перезапусков, и это единственный признак, который нельзя
/// подделать со стороны.
pub fn upgrade(registry: &Registry, wait: std::time::Duration) -> Upgrade {
    upgrade_processes(registry, live(registry), wait)
}

/// То же, но список процессов дан снаружи — чтобы решение по каждому проверялось на
/// подготовленных данных, а не на живых процессах машины.
pub fn upgrade_processes(
    registry: &Registry,
    processes: Vec<Live>,
    wait: std::time::Duration,
) -> Upgrade {
    let mut targets: Vec<Outcome> = Vec::new();
    let mut pending: Vec<usize> = Vec::new();

    let myself = std::process::id();
    for process in processes {
        // Себя не трогаем: `bin_up` — тоже процесс с этим именем, и «перезапустить самого себя»
        // посреди собственного отчёта закончилось бы отчётом о несуществующем.
        if process.pid == myself {
            continue;
        }
        let entry = registry.read(process.pid);
        let outcome = Outcome {
            pid: process.pid,
            restarts_before: process.restarts,
            role: process.role,
            version_before: process.version.clone(),
            version_after: process.version.clone(),
            verdict: Verdict::AlreadyNew,
            project: entry.as_ref().and_then(|item| item.project.clone()),
            view: entry.as_ref().and_then(|item| item.view.clone()),
        };
        if !process.replaced {
            // Файл на диске тот же, что исполняется: перезапускать нечего. Тишина здесь —
            // правильный ответ: человек ничего не менял и не должен получать отчёт об изменении.
            targets.push(outcome);
            continue;
        }
        if entry.is_none() {
            // Записи нет — процесс собран до появления `SIGUSR2`, и сигнал по умолчанию его
            // ЗАВЕРШИТ. Молча убить чужую работу ради отчёта нельзя, поэтому отказ, а не попытка.
            targets.push(Outcome {
                verdict: Verdict::Unsupported,
                ..outcome
            });
            continue;
        }
        match send_reload(process.pid) {
            Ok(()) => {
                pending.push(targets.len());
                targets.push(outcome);
            }
            Err(reason) => {
                targets.push(Outcome {
                    verdict: Verdict::Failed { reason },
                    ..outcome
                });
            }
        }
    }

    // Проверка ответа: процесс обязан подняться на новой версии. Ждём всех вместе, а не по
    // очереди, — иначе четыре процесса ждались бы четыре раза дольше.
    let deadline = std::time::Instant::now() + wait;
    while !pending.is_empty() && std::time::Instant::now() < deadline {
        pending.retain(|index| {
            let target = &mut targets[*index];
            if !alive(target.pid) {
                target.verdict = Verdict::Failed {
                    reason: "процесс завершился".to_string(),
                };
                return false;
            }
            match registry.read(target.pid) {
                // Версии мало: перезапуск мог ещё не случиться, а запись прежнего процесса уже
                // говорит «та же версия» — тогда отчёт похоронил бы живое место. Счётчик
                // перезапусков растёт ровно один раз, в новом образе, и соврать не может.
                Some(entry)
                    if entry.version == crate::VERSION
                        && entry.restarts > target.restarts_before =>
                {
                    target.version_after = Some(entry.version);
                    target.project = entry.project.clone();
                    target.view = entry.view.clone();
                    target.verdict = if entry.resumed == Some(true) {
                        Verdict::Restarted
                    } else {
                        // Сервер дескрипторов не теряет, но места у него нет: для него это
                        // нормальный исход, а не потеря состояния.
                        match entry.role {
                            Role::Tui => Verdict::RestartedWithoutState,
                            _ => Verdict::Restarted,
                        }
                    };
                    false
                }
                _ => true,
            }
        });
        if !pending.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    for index in pending {
        targets[index].verdict = Verdict::Failed {
            reason: "не ответил на SIGUSR2 за отведённое время".to_string(),
        };
    }

    Upgrade {
        installed: crate::VERSION.to_string(),
        targets,
    }
}

/// Посылает `SIGUSR2` процессу.
fn send_reload(pid: u32) -> Result<(), String> {
    let kill = ["/bin/kill", "/usr/bin/kill"]
        .into_iter()
        .find(|path| Path::new(path).exists())
        .unwrap_or("kill");
    let output = std::process::Command::new(kill)
        .arg("-USR2")
        .arg(pid.to_string())
        .output()
        .map_err(|err| format!("не удалось позвать kill: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(if reason.is_empty() {
        format!("kill отказал кодом {}", output.status)
    } else {
        reason
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("tasq-runtime-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("каталог");
        path
    }

    fn process(pid: u32, replaced: bool, restarts: u32) -> Live {
        Live {
            pid,
            exe: PathBuf::from("/usr/local/bin/tasq"),
            replaced,
            version: Some("0.11.7".to_string()),
            role: Some(Role::Tui),
            restarts,
        }
    }

    /// Процесс с установленным файлом не трогается: сигнал не нужен, и в отчёте это «уже новый».
    #[test]
    fn a_process_on_the_installed_binary_is_left_alone() {
        let dir = temp("already");
        let registry = Registry::at(&dir);
        let report = upgrade_processes(
            &registry,
            vec![process(999_998, false, 0)],
            std::time::Duration::from_millis(0),
        );
        assert_eq!(report.targets.len(), 1);
        assert_eq!(report.targets[0].verdict, Verdict::AlreadyNew);
        assert_eq!(report.already(), 1);
        assert_eq!(report.failed(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Процесс без записи реестра не получает сигнал: по умолчанию `SIGUSR2` его завершает, и
    /// «обновление» старого бинаря стало бы тихим убийством работы.
    #[test]
    fn a_process_without_a_registry_entry_is_not_signalled() {
        let dir = temp("unsupported");
        let registry = Registry::at(&dir);
        // pid заведомо не наш: если бы сигнал всё-таки послали, процесс бы не пострадал, но
        // проверяется решение, а не последствие.
        let report = upgrade_processes(
            &registry,
            vec![process(999_997, true, 0)],
            std::time::Duration::from_millis(0),
        );
        assert_eq!(report.targets[0].verdict, Verdict::Unsupported);
        assert_eq!(report.unsupported(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Отказ `kill` возвращается причиной, а не молчанием: иначе отчёт сказал бы «перезапускаю»
    /// о процессе, которому сигнал не доставлен.
    #[test]
    fn a_failed_signal_reports_the_reason() {
        // pid, которого нет: `kill` отвечает «No such process» и кодом 1.
        let error = send_reload(999_996).expect_err("сигнал несуществующему процессу удался");
        assert!(!error.is_empty(), "причина отказа пустая");
    }

    /// Отчёт считает итоги из того же списка, что и строки: два счётчика разошлись бы.
    #[test]
    fn the_report_totals_match_its_lines() {
        let dir = temp("totals");
        let registry = Registry::at(&dir);
        let report = upgrade_processes(
            &registry,
            vec![process(999_995, false, 0), process(999_994, true, 0)],
            std::time::Duration::from_millis(0),
        );
        let text = report.text();
        assert!(text.contains("найдено процессов tasq: 2"), "{text}");
        assert!(text.contains("уже новых: 1"), "{text}");
        assert!(text.contains("не поддерживают: 1"), "{text}");
        assert!(
            text.contains(&format!("пользователь {}", user_id())),
            "{text}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_registration_is_visible_while_alive_and_removed_on_drop() {
        let dir = temp("reg");
        let registry = Registry::at(&dir);
        let pid = std::process::id();
        {
            let mut registration = Registration::start(registry.clone(), Role::Tui, false);
            registration.note_view("TASQDEV", "kanban");
            let entry = registry.read(pid).expect("запись видна живому процессу");
            assert_eq!(entry.version, crate::VERSION);
            assert_eq!(entry.role, Role::Tui);
            assert_eq!(entry.project.as_deref(), Some("TASQDEV"));
            assert_eq!(entry.view.as_deref(), Some("kanban"));
        }
        assert!(registry.read(pid).is_none(), "запись пережила выход");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stale_entry_for_a_dead_pid_is_ignored() {
        let dir = temp("stale");
        let registry = Registry::at(&dir);
        // 999999 — pid, которого нет: /proc/999999 не существует.
        registry.write(&Entry {
            pid: 999_999,
            version: "0.0.1".to_string(),
            role: Role::Mcp,
            restarts: 0,
            resumed: None,
            started_at: crate::db::now_iso(),
            project: None,
            view: None,
        });
        assert!(
            registry.read(999_999).is_none(),
            "мёртвый процесс показан живым"
        );
        assert!(registry.entries().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_our_own_tasq_processes_are_found() {
        let root = temp("proc");
        let uid = user_id();
        // Свой процесс под нужным именем и свой под чужим; «чужой по владельцу» проверяется
        // отдельно — владельца каталога меняет только chown, а он требует прав.
        for (pid, target) in [
            ("101", "/usr/local/bin/tasq"),
            ("102", "/usr/bin/bash"),
            ("103", "/usr/local/bin/tasq (deleted)"),
        ] {
            let process = root.join(pid);
            fs::create_dir_all(&process).expect("каталог процесса");
            std::os::unix::fs::symlink(target, process.join("exe")).expect("ссылка");
        }
        // Процесс без ссылки на exe (например, ядро) не должен ломать разбор.
        fs::create_dir_all(root.join("104")).expect("каталог без exe");

        let found = scan_proc(&root, uid, "tasq");
        assert_eq!(
            found.iter().map(|item| item.pid).collect::<Vec<_>>(),
            vec![101, 103],
            "найдено не то: {found:?}"
        );
        assert!(found[1].replaced, "заменённый файл не распознан");
        assert_eq!(found[1].exe, PathBuf::from("/usr/local/bin/tasq"));

        // Чужой пользователь: тот же разбор, но владелец не тот — ни одного своего процесса.
        assert!(scan_proc(&root, uid + 1, "tasq").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_replaced_binary_is_recognised_by_the_deleted_mark() {
        let (path, replaced) = split_deleted(Path::new("/home/u/.local/bin/tasq (deleted)"));
        assert_eq!(path, PathBuf::from("/home/u/.local/bin/tasq"));
        assert!(replaced);

        let (path, replaced) = split_deleted(Path::new("/home/u/.local/bin/tasq"));
        assert_eq!(path, PathBuf::from("/home/u/.local/bin/tasq"));
        assert!(!replaced, "живой файл принят за заменённый");
    }

    #[test]
    fn the_screen_state_survives_the_round_trip() {
        let dir = temp("state");
        let registry = Registry::at(&dir);
        let _registration = Registration::start(registry.clone(), Role::Tui, false);

        let state = ScreenState {
            project: "TASQDEV".to_string(),
            view: "kanban".to_string(),
            mode: "board".to_string(),
            node: Some("TASQDEV-26.5".to_string()),
            hide_done: true,
            show_archived: false,
            branch: Some("feature".to_string()),
            theme: Some("nord".to_string()),
            list_scroll: 7,
            card_scroll: 2,
            detail_scroll: 1,
            column_scroll: vec![3, 0, 1],
            restarts: 1,
        };
        let path = state.save(&registry).expect("файл состояния");
        assert_eq!(path, registry.resume_path(std::process::id()));

        let back = ScreenState::read(&path).expect("состояние прочитано");
        assert_eq!(back.project, "TASQDEV");
        assert_eq!(back.view, "kanban");
        assert_eq!(back.node.as_deref(), Some("TASQDEV-26.5"));
        assert!(back.hide_done);
        assert_eq!(back.branch.as_deref(), Some("feature"));
        assert_eq!(back.column_scroll, vec![3, 0, 1]);
        assert!(!path.exists(), "файл состояния не убран после чтения");

        // Битый файл — «состояния нет», а не паника.
        fs::write(&path, "{").expect("мусор");
        assert!(
            ScreenState::read(&path).is_none(),
            "битый файл принят за состояние"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
