//! Ресурсы MCP: документы, которые сервер отдаёт по требованию.
//!
//! Зачем отдельная поверхность, если есть инструменты. Инструкция — не действие: её читают один
//! раз в начале работы, и способов передать её три, с разной ценой.
//!
//! - **tool** приходит только по явному вызову, о котором модель должна знать заранее. Инструкцию
//!   в инструмент кладут неохотно именно поэтому: чтобы её получить, надо уже знать, что звать.
//! - **prompt** клиент подставляет целиком при выборе, то есть занимает контекст всегда — даже
//!   когда работа другая.
//! - **resource** модель читает по требованию: URI виден в `resources/list`, содержимое
//!   забирается только когда нужно. Одна копия текста в репозитории, правится через git, а не
//!   пересказывается в промпте сессии, в скилле и в документации по отдельности.
//!
//! Текст ресурса лежит файлом в `skills/` и вшивается в бинарь: бинарь, установленный на машине,
//! обязан отдавать ту же инструкцию, что и репозиторий, — иначе «сервер новее скилла» или наоборот.

use serde_json::{Value, json};

/// Один ресурс: адрес, подпись и тело.
pub struct Resource {
    /// URI по схеме `<имя>://<раздел>/<файл>`: так клиент отличает наши ресурсы от чужих.
    pub uri: &'static str,
    /// Короткое имя для списка — то, что человек увидит в интерфейсе клиента.
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub mime: &'static str,
    /// Тело. `include_str!` — чтобы не зависеть от текущего каталога и установки.
    pub body: &'static str,
}

/// Все ресурсы сервера.
///
/// Список короткий и ручной: ресурс — это документ, который кто-то обещает поддерживать, а не
/// автоматически собранный каталог. Гейт `surface_checks::every_resource_has_a_body` следит, чтобы
/// объявленный ресурс не оказался пустым, а файл в `skills/` — не остался без объявления.
pub const RESOURCES: &[Resource] = &[Resource {
    uri: "tasq://skill/workflow",
    name: "workflow",
    // Заголовок и описание видны в `resources/list`, то есть тоже на проводе: клиент выбирает
    // ресурс по ним, и русская строка сужала бы круг тех, кто им воспользуется.
    title: "How to work with this tracker",
    description: "The agent procedure: take a lease, work, close, leave a trace",
    mime: "text/markdown",
    body: include_str!("../../skills/workflow.md"),
}];

/// Найти ресурс по URI.
pub fn by_uri(uri: &str) -> Option<&'static Resource> {
    RESOURCES.iter().find(|resource| resource.uri == uri)
}

/// `resources/list`: без тела — тела едут отдельным запросом, иначе список весит как вся
/// документация сразу.
pub fn list() -> Value {
    json!({
        "resources": RESOURCES
            .iter()
            .map(|resource| json!({
                "uri": resource.uri,
                "name": resource.name,
                "title": resource.title,
                "description": resource.description,
                "mimeType": resource.mime,
            }))
            .collect::<Vec<_>>()
    })
}

/// `resources/read`: одно содержимое плюс MIME.
pub fn read(resource: &Resource) -> Value {
    json!({
        "contents": [{
            "uri": resource.uri,
            "mimeType": resource.mime,
            "text": resource.body,
        }]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Объявленный ресурс обязан иметь тело и уникальный URI.
    ///
    /// Пустое тело — не «документ в работе», а обещание, которое не выполнено: клиент получит
    /// пустую строку и не поймёт, что инструкции нет. Уникальность нужна потому, что поиск идёт
    /// по URI, и второй ресурс с тем же адресом был бы недостижим молча.
    #[test]
    fn every_resource_has_a_body_and_a_unique_uri() {
        for resource in RESOURCES {
            assert!(
                resource.body.trim().len() > 200,
                "{}: тело подозрительно короткое ({} символов)",
                resource.uri,
                resource.body.trim().len()
            );
            assert!(
                resource.uri.starts_with("tasq://"),
                "{}: URI вне схемы tasq://",
                resource.uri
            );
        }
        let mut uris: Vec<&str> = RESOURCES.iter().map(|r| r.uri).collect();
        uris.sort_unstable();
        let unique = {
            let mut copy = uris.clone();
            copy.dedup();
            copy
        };
        assert_eq!(uris, unique, "URI не повторяются");
    }

    /// Каждый файл в `skills/` объявлен ресурсом, и наоборот.
    ///
    /// Проверка в обе стороны: файл без объявления недостижим для клиента (лежит и никому не
    /// виден), а объявление без файла не соберётся — но тогда ошибка будет про `include_str!`,
    /// то есть про сборку, а не про забытый ресурс.
    #[test]
    fn every_file_in_skills_is_declared() {
        let declared: Vec<String> = RESOURCES
            .iter()
            .map(|resource| {
                resource
                    .uri
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        for entry in std::fs::read_dir("skills").expect("каталог skills") {
            let path = entry.expect("запись каталога").path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("имя файла")
                .to_string();
            assert!(
                declared.contains(&stem),
                "{} есть в skills/, но не объявлен ресурсом — клиент его не увидит",
                path.display()
            );
        }
    }

    /// Список не тащит тела: иначе `resources/list` весит как вся документация.
    #[test]
    fn the_list_carries_no_bodies() {
        let listed = list();
        let text = listed.to_string();
        let first = RESOURCES[0].body.lines().next().unwrap_or_default();
        assert!(
            !text.contains(first),
            "в списке оказалось тело ресурса: {first}"
        );
    }

    #[test]
    fn read_returns_the_body_and_mime() {
        let resource = by_uri("tasq://skill/workflow").expect("ресурс объявлен");
        let content = read(resource);
        assert_eq!(content["contents"][0]["mimeType"], json!("text/markdown"));
        assert_eq!(content["contents"][0]["text"], json!(resource.body));
        assert!(by_uri("tasq://nope").is_none());
    }
}
