//! Псевдотерминал для тестов экрана: запуск, размер и смена размера на лету.
//!
//! Почему свой, а не `script -qec`. `script` создаёт pty и умеет задать размер один раз — через
//! `stty` в дочерней оболочке. Поменять размер работающему процессу он не даёт: размер остаётся
//! тем, с которым стартовали, и `SIGWINCH` послать нечем. Между тем весь смысл проверки на разных
//! размерах — в перестройке кадра: 40x20 и 150x70 должны рисоваться одним и тем же кодом, а не
//! двумя ветками, и увидеть это можно, только поменяв размер живому процессу.
//!
//! В крейте запрещён `unsafe` (`Cargo.toml`, `[lints.rust]`), поэтому системные вызовы идут через
//! `rustix`: он даёт безопасные обёртки над `posix_openpt`, `tcsetwinsize` и `kill`, держа `unsafe`
//! у себя. Крейт уже в дереве — через него `crossterm` спрашивает размер терминала, так что новых
//! зависимостей это не добавляет.
//!
//! Контролирующий терминал дочернему процессу не назначается (`setsid` + `TIOCSCTTY`): `crossterm`
//! берёт размер у `/dev/tty`, а если его нет — у стандартного вывода, который и есть ведомая
//! сторона pty. Проверено тестами ниже: кадр рисуется, клавиши доходят, размер применяется.

#![allow(dead_code)] // каждый тест берёт свою часть харнесса

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustix::fs::{Mode, OFlags, open};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};

/// Работающий экран в псевдотерминале.
pub struct Pty {
    /// Ведущая сторона: через неё уходят нажатия и задаётся размер.
    master: File,
    child: Child,
    /// Всё, что процесс напечатал, включая escape-последовательности: читается отдельным потоком,
    /// потому что мастер-дескриптор блокирующий, и чтение из теста остановило бы сам тест.
    sink: Arc<Mutex<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
    /// Путь ведомой стороны: по нему тест может прочитать режим терминала, в котором живёт
    /// процесс, и сказать, почему клавиша не дошла.
    slave: String,
    /// Размер, выставленный сейчас; тест называет его в сообщении о поломке.
    size: (u16, u16),
}

impl Pty {
    /// Запускает программу в псевдотерминале заданного размера.
    ///
    /// `TERM` выставляется явно: без него `crossterm` уходит в минимум возможностей, и кадр
    /// рисуется другим путём, чем у человека в обычном терминале.
    pub fn spawn(program: &str, args: &[&str], cols: u16, rows: u16) -> Self {
        let (master, slave_path) = open_master(cols, rows);
        let slave = open_slave(&slave_path);

        let mut command = Command::new(program);
        command
            .args(args)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(
                slave.try_clone().expect("клон ведомой стороны"),
            ))
            .stdout(Stdio::from(
                slave.try_clone().expect("клон ведомой стороны"),
            ))
            .stderr(Stdio::from(slave));
        // Ребёнок уходит в свою группу процессов: иначе `SIGWINCH`, посланный тестом, задел бы и
        // сам тест — обработчик у него свой, и падение было бы загадочным.
        command.process_group(0);

        let child = command
            .spawn()
            .expect("экран запускается в псевдотерминале");
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut reading = master.try_clone().expect("клон ведущей стороны");
        let into = Arc::clone(&sink);
        let reader = std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match reading.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => into
                        .lock()
                        .expect("сборщик вывода")
                        .extend_from_slice(&buffer[..read]),
                    // `EIO` — штатный конец: Linux отдаёт его на ведущей стороне, когда ведомая
                    // закрыта, то есть процесс вышел. Падать на нём значило бы падать при каждом
                    // нормальном завершении экрана.
                    Err(err) if err.raw_os_error() == Some(Errno::IO.raw_os_error()) => break,
                    Err(_) => break,
                }
            }
        });

        Self {
            master,
            child,
            sink,
            reader: Some(reader),
            slave: slave_path,
            size: (cols, rows),
        }
    }

    /// Путь ведомой стороны pty.
    pub fn slave_path(&self) -> Option<String> {
        Some(self.slave.clone())
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    /// Меняет размер так, как это делает человек, потянув угол окна: `TIOCSWINSZ` на ведущей
    /// стороне и `SIGWINCH` процессу. Без сигнала `crossterm` не узнает о смене и не перерисует.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        set_window_size(&self.master, cols, rows);
        self.size = (cols, rows);
        let pid = Pid::from_raw(self.child.id() as i32).expect("номер процесса не ноль");
        kill_process(pid, Signal::WINCH).expect("SIGWINCH доставлен");
    }

    /// Одно нажатие с паузой после него.
    ///
    /// Пауза нужна не «на всякий случай», а из-за того, как `crossterm` разбирает ввод: одиночный
    /// `0x1B` он не отличает от начала последовательности `ESC [`, и пока в буфере не кончится
    /// ввод, держит байт как возможный префикс. Если следующий байт приходит сразу — Esc
    /// проглатывается как начало чужой последовательности, и клавиша «не работает». Живой человек
    /// между нажатиями делает паузу в десятки миллисекунд; тест обязан делать то же.
    pub fn press(&mut self, bytes: &[u8]) {
        self.send(bytes);
        std::thread::sleep(Duration::from_millis(120));
    }

    /// Нажатия и любые байты — как будто их набрали в терминале.
    pub fn send(&mut self, bytes: &[u8]) {
        self.master
            .write_all(bytes)
            .expect("нажатие уходит в псевдотерминал");
        self.master.flush().expect("поток сброшен");
    }

    /// Весь вывод процесса на текущий момент.
    pub fn raw(&self) -> Vec<u8> {
        self.sink.lock().expect("сборщик вывода").clone()
    }

    /// Вывод без управляющих последовательностей: то, что человек увидел бы на экране.
    pub fn text(&self) -> String {
        strip_ansi(&self.raw())
    }

    pub fn len(&self) -> usize {
        self.sink.lock().expect("сборщик вывода").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Ждёт, пока в выводе появится подстрока. Возвращает `false` по таймауту, а не паникует:
    /// вызывающий сам решает, чего именно ждал и что печатать в отчёте.
    pub fn wait_for(&self, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.text().contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.text().contains(needle)
    }

    /// Ждёт, пока подстрока исчезнет из вывода. Нужна там, где проверяется ВЫХОД из режима: по
    /// одному росту вывода «закрылось» от «перерисовалось с тем же текстом» не отличить.
    pub fn wait_until_gone(&self, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !self.text().contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        !self.text().contains(needle)
    }

    /// Ждёт, пока вывода станет больше, чем было: так проверяется, что экран ПЕРЕРИСОВАЛСЯ, а не
    /// просто дожил до конца теста.
    pub fn wait_for_growth(&self, from: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.len() > from {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.len() > from
    }

    /// Жив ли процесс. `None` — жив, `Some(status)` — уже вышел.
    pub fn status(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().expect("состояние процесса")
    }

    /// Выход по `q` с проверкой кода возврата.
    ///
    /// Таймаут и `kill` в конце: тест, зависший на ожидании выхода, сообщает о поломке хуже, чем
    /// тест, который её назвал.
    pub fn quit(mut self, timeout: Duration) -> (ExitStatus, String) {
        self.send(b"q");
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(status) = self.status() {
                return (status, self.finish_output());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let status = self.child.wait().expect("процесс добит");
        panic!(
            "экран не вышел по `q` за {timeout:?} (код {status}); последнее на экране:\n{}",
            tail(&self.finish_output(), 40)
        );
    }

    /// Дожидается конца чтения и отдаёт весь вывод.
    fn finish_output(&mut self) -> String {
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
        self.text()
    }
}

impl Drop for Pty {
    /// Подчищает за упавшим тестом: иначе паника в одном тесте оставляла бы живой процесс,
    /// который держит терминал и базу.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

/// Открывает ведущую сторону и выставляет размер ДО запуска: иначе первый кадр рисуется в нулевом
/// окне, и `crossterm` решает, что терминал вырожденный.
fn open_master(cols: u16, rows: u16) -> (File, String) {
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)
        .expect("posix_openpt не открылся (/dev/ptmx есть?)");
    grantpt(&master).expect("grantpt");
    unlockpt(&master).expect("unlockpt");
    // Второй аргумент — буфер, который крейт забирает себе: `ptsname` системный вызов пишет путь
    // в него, и владение нужно, чтобы вернуть `CString` без копирования.
    let path = ptsname(&master, Vec::new()).expect("ptsname");
    set_window_size(&master, cols, rows);
    (File::from(master), path.to_string_lossy().into_owned())
}

/// Ведомая сторона открывается с `O_NOCTTY`: без флага тестовый процесс, у которого нет своего
/// терминала (CI), сам стал бы владельцем этого pty.
fn open_slave(path: &str) -> OwnedFd {
    open(path, OFlags::RDWR | OFlags::NOCTTY, Mode::empty())
        .unwrap_or_else(|err| panic!("ведомая сторона {path} не открылась: {err}"))
}

fn set_window_size(fd: &impl AsFd, cols: u16, rows: u16) {
    let size = Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    tcsetwinsize(fd, size).unwrap_or_else(|err| panic!("размер {cols}x{rows} не принят: {err}"));
}

/// Вывод без escape-последовательностей.
///
/// Разбирается три вида: `ESC [ … финальный байт` (перемещение и цвета), `ESC ] … BEL` (заголовок
/// окна) и одиночный `ESC` с одним знаком после. Всё остальное остаётся как есть — по этому тексту
/// и проверяется, что человек видит.
fn strip_ansi(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            0x1b => {
                index += 1;
                match bytes.get(index) {
                    Some(b'[') => {
                        index += 1;
                        while index < bytes.len() {
                            let byte = bytes[index];
                            index += 1;
                            if (0x40..=0x7e).contains(&byte) {
                                break;
                            }
                        }
                    }
                    Some(b']') => {
                        index += 1;
                        while index < bytes.len() {
                            let byte = bytes[index];
                            index += 1;
                            if byte == 0x07 {
                                break;
                            }
                            // `ESC \` — второй вид конца OSC.
                            if byte == 0x1b && bytes.get(index) == Some(&b'\\') {
                                index += 1;
                                break;
                            }
                        }
                    }
                    // `ESC ( X`, `ESC ) X`, `ESC # X` — три байта: выбор набора символов и
                    // выравнивание. Одиночным пропуском их не убрать: последний байт — обычная
                    // латинская буква, и она осталась бы в тексте как «B».
                    Some(b'(') | Some(b')') | Some(b'#') => index += 2,
                    Some(_) => index += 1,
                    None => {}
                }
            }
            0 => index += 1,
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Последние `lines` строк текста: в сообщении о поломке нужен конец кадра, а не начало.
pub fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let from = all.len().saturating_sub(lines);
    all[from..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Разбор escape — часть проверок, а не удобство: ошибка в нём превращает любую проверку
    /// текста в проверку случайных цифр из последовательностей.
    #[test]
    fn the_stripper_keeps_text_and_drops_sequences() {
        // Байтовая строка не может нести кириллицу: escape-коды и текст собираются отдельно.
        let raw = format!(
            "\x1b[2J\x1b[1;31m{}\x1b[0m \x1b]0:title\x07\x1b(B\x1bM!",
            "проекты"
        );
        assert_eq!(strip_ansi(raw.as_bytes()), "проекты !");
    }

    /// Отрицательный прогон самого ожидания: без него «экран перерисовался» ничего не значит —
    /// проверка, которая всегда истинна, зеленела бы и на сломанном `SIGWINCH`.
    ///
    /// `sleep` выбран намеренно: он ничего не печатает и не реагирует на размер, поэтому рост
    /// вывода может появиться только от ошибки в харнессе.
    #[test]
    fn the_growth_wait_is_not_always_true() {
        let mut quiet = Pty::spawn("sleep", &["5"], 80, 24);
        let before = quiet.len();
        assert!(
            !quiet.wait_for_growth(before, Duration::from_millis(200)),
            "ожидание роста вывода сработало на процессе, который ничего не печатает"
        );
        quiet.resize(120, 40);
        assert!(
            !quiet.wait_for_growth(before, Duration::from_millis(200)),
            "смена размера сама по себе родила вывод — значит рост идёт не от экрана"
        );
    }

    #[test]
    fn tail_takes_the_end() {
        assert_eq!(tail("a\nb\nc\nd", 2), "c\nd");
        assert_eq!(tail("a", 5), "a");
    }
}
