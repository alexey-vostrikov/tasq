//! Профили инструментов: что видно в `tools/list` (spec §13.1).
//!
//! Профиль сужает каталог, а не права базы: скрытый инструмент нельзя вызвать и через
//! `tools/call` — иначе профиль был бы только косметикой.

/// Профиль MCP-сервера.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// Всё, включая миграцию и удаление.
    Full,
    /// Рабочее ядро: только то, что реально вызывалось (замер по таблице `calls`, spec §13.2).
    ///
    /// Не заменяет `agent`: ядро отвечает на вопрос «что нужно всегда», а `agent` — «что
    /// безопасно показать агенту». Поэтому `node_delete` и `node_move` в ядро входят (их зовут),
    /// а в `agent` — нет.
    Core,
    /// Повседневная работа агента: без delete/restore/move и без переноса данных.
    Agent,
    /// Только чтение: ни одна мутирующая команда не видна.
    ReadOnly,
    /// Перенос данных: импорт и экспорт плюс минимум для просмотра.
    Migration,
}

impl Profile {
    /// Все профили в порядке отображения: от полного к узкому.
    ///
    /// Список, а не перечисление по месту. Профили показываются в `docs/mcp-tools.md` и в таблице
    /// `tasq tokens`; пока порядок задавался в каждом месте отдельно, новый профиль появлялся в
    /// одном и забывался в другом — то есть ровно то расхождение копий, из-за которого здесь вообще
    /// есть единое объявление.
    pub const ALL: &[Profile] = &[
        Profile::Full,
        Profile::Core,
        Profile::Agent,
        Profile::ReadOnly,
        Profile::Migration,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "full" => Some(Profile::Full),
            "core" => Some(Profile::Core),
            "agent" => Some(Profile::Agent),
            "read-only" | "readonly" => Some(Profile::ReadOnly),
            "migration" => Some(Profile::Migration),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Full => "full",
            Profile::Core => "core",
            Profile::Agent => "agent",
            Profile::ReadOnly => "read-only",
            Profile::Migration => "migration",
        }
    }

    /// Целевой бюджет схем в токенах (spec §13.2).
    pub fn budget(self) -> usize {
        match self {
            Profile::Full => 6_000,
            Profile::Core => 3_000,
            Profile::Agent => 4_000,
            Profile::ReadOnly => 2_000,
            Profile::Migration => 800,
        }
    }

    /// Имена инструментов, которые профиль показывает.
    ///
    /// Список задан явно, а не фильтром «по флагу read-only»: так состав профиля виден
    /// в одном месте и не меняется незаметно при добавлении нового инструмента.
    /// Почему `comment_update` есть в `full`, но не в `agent`: бюджет.
    ///
    /// Схема инструмента стоит около 120 токенов, и профиль `agent` упирается в свои 4 000 ровно
    /// на ней (замер: 4005 при добавлении). Правка своего комментария агенту полезна, но не
    /// настолько, чтобы вытеснять этим бюджет: обещание «агент укладывается в 4 000» важнее одной
    /// операции, у которой есть замена — удалить и написать заново, потеряв дату. Поэтому
    /// инструмент остаётся в `full`, где бюджет 6 000 и запас есть.
    ///
    /// Это осознанная разница, а не забытое место: `comment_update` объявлен в `src/surface.rs`,
    /// и сторож профилей проверяет, что каждое имя в профиле существует в объявлении.
    pub fn tools(self) -> &'static [&'static str] {
        match self {
            Profile::Full => ALL_TOOLS,
            // Состав — по замеру употребления, а не по замыслу: таблица `calls` в метрической
            // базе за всё время работы, свёрнутая с именами CLI (одна операция зовётся `show` из
            // CLI и `node_get` из MCP). Сюда попало всё, что вызывалось хотя бы раз и уложилось
            // в 3 000 токенов; инструменты с нулём вызовов остаются в `full`.
            //
            // Границу двигать только вместе с новым замером: «мне понадобится» — не повод, иначе
            // профиль вернётся к отметке 5 868, от которой его и отделяли.
            Profile::Core => &[
                "node_update",
                "comment_add",
                "node_create",
                "node_get",
                "tasq_claim",
                "tasq_release",
                "node_list",
                "tasq_link",
                "tasq_stats",
                "activity_log",
                "tasq_risk",
                "tasq_renew",
                "tasq_graph",
                "node_delete",
                "tasq_holdings",
                "node_move",
                "node_batch_update",
                "tasq_next",
                "comment_list",
                "tasq_dashboard",
                "tasq_burnup",
            ],
            // Заметки и резервации не входят: за всё время работы в базе ноль заметок и
            // ни одной резервации вне TASQDEV, а вместе они стоят 324 токена из 4000. Оба
            // инструмента остаются в `full` и включаются там, где они нужны.
            Profile::Agent => &[
                "tasq_init",
                "project_list",
                "project_update",
                "project_select",
                "node_create",
                "node_get",
                "node_update",
                "node_list",
                "node_archive",
                "tasq_context",
                "tasq_next",
                "tasq_claim",
                "tasq_renew",
                "tasq_release",
                "tasq_holdings",
                "tasq_link",
                "tasq_unlink",
                "tasq_graph",
                "comment_add",
                "comment_list",
                "note_list",
                "note_search",
                "activity_log",
                "session_diff",
                "tasq_history",
                "tasq_search",
                "tasq_dashboard",
                "tasq_stats",
                "tasq_burnup",
            ],
            Profile::ReadOnly => &[
                "project_list",
                "node_get",
                "node_list",
                "tasq_context",
                "tasq_next",
                "tasq_holdings",
                "tasq_graph",
                "comment_list",
                "note_list",
                "note_search",
                "activity_log",
                "session_diff",
                "tasq_history",
                "tasq_search",
                "tasq_dashboard",
                "tasq_stats",
                "tasq_burnup",
                "tasq_risk",
            ],
            Profile::Migration => &[
                "tasq_init",
                "project_list",
                "project_create",
                "node_get",
                "tasq_import",
                "tasq_export",
            ],
        }
    }

    /// Имена всех профилей одной строкой — подсказка при неверном значении.
    ///
    /// Выводится из `ALL`, а не пишется рядом с обработчиком ошибки: строка «allowed: full, agent,
    /// read-only, migration» стояла в трёх сообщениях и после добавления профиля врала во всех
    /// трёх.
    pub fn names_hint() -> String {
        Self::ALL
            .iter()
            .map(|profile| profile.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Показывает ли профиль инструмент.
    pub fn allows(self, name: &str) -> bool {
        self.tools().contains(&name)
    }
}

/// Полный каталог v1: 42 инструмента из ТЗ плюс `tasq_risk` из M6 — всего 43 (spec §13.2).
pub const ALL_TOOLS: &[&str] = &[
    // Инициализация и проекты (4)
    "tasq_init",
    "project_create",
    "project_list",
    "project_update",
    "project_delete",
    "project_select",
    // Узлы (9)
    "node_create",
    "node_get",
    "node_update",
    "node_list",
    "node_move",
    "node_reorder",
    "node_archive",
    "node_delete",
    "node_restore",
    // Дерево и рекомендации (2)
    "tasq_context",
    "tasq_next",
    // Аренды (3)
    "tasq_claim",
    "tasq_renew",
    "tasq_release",
    // Ресурсы (2)
    "tasq_reserve",
    "tasq_holdings",
    // Зависимости (3)
    "tasq_link",
    "tasq_unlink",
    "tasq_graph",
    // Комментарии (3)
    "comment_add",
    "comment_list",
    "comment_delete",
    "comment_update",
    // Заметки (4)
    "note_save",
    "note_list",
    "note_search",
    "note_delete",
    // Шаблоны (4)
    "template_save",
    "template_list",
    "template_apply",
    "template_delete",
    // Активность (4)
    "activity_log",
    "session_diff",
    "node_batch_update",
    "tasq_history",
    // Поиск и обзоры (4)
    "tasq_search",
    "tasq_dashboard",
    "tasq_stats",
    "tasq_burnup",
    "tasq_risk",
    // Перенос данных (2)
    "tasq_export",
    "tasq_import",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_profile_has_exactly_the_declared_catalogue() {
        // Число больше не записано здесь: каталог обязан совпадать с объявлением
        // (`crate::surface`), и сверка идёт по именам, а не по длине. Раньше тут стояло 46 —
        // и добавление инструмента в объявление краснело сразу в трёх местах, каждое со своей
        // цифрой.
        let mut declared: Vec<&str> = crate::surface::OPERATIONS
            .iter()
            .map(|op| op.tool)
            .collect();
        declared.sort_unstable();
        let mut catalogue: Vec<&str> = ALL_TOOLS.to_vec();
        catalogue.sort_unstable();
        assert_eq!(
            catalogue, declared,
            "каталог профиля full и объявление разошлись"
        );
        let mut unique = catalogue.clone();
        unique.dedup();
        assert_eq!(unique.len(), catalogue.len(), "имена не повторяются");
        assert_eq!(Profile::Full.tools().len(), ALL_TOOLS.len());
    }

    #[test]
    fn every_profile_is_a_subset_of_full() {
        for profile in [
            Profile::Core,
            Profile::Agent,
            Profile::ReadOnly,
            Profile::Migration,
        ] {
            for name in profile.tools() {
                assert!(
                    ALL_TOOLS.contains(name),
                    "профиль {} ссылается на неизвестный инструмент {name}",
                    profile.as_str()
                );
            }
        }
    }

    #[test]
    fn read_only_has_no_mutating_tools() {
        for forbidden in [
            "node_create",
            "node_update",
            "node_delete",
            "tasq_claim",
            "tasq_release",
            "tasq_import",
        ] {
            assert!(
                !Profile::ReadOnly.allows(forbidden),
                "read-only не должен показывать {forbidden}"
            );
        }
    }

    #[test]
    fn agent_cannot_delete_or_move_data() {
        for forbidden in ["node_delete", "node_restore", "node_move", "tasq_import"] {
            assert!(!Profile::Agent.allows(forbidden), "agent: {forbidden}");
        }
        assert!(Profile::Agent.allows("tasq_claim"));
    }

    #[test]
    fn migration_profile_is_about_data_movement() {
        assert!(Profile::Migration.allows("tasq_import"));
        assert!(Profile::Migration.allows("tasq_export"));
        assert!(!Profile::Migration.allows("tasq_claim"));
        assert_eq!(Profile::Migration.tools().len(), 6);
    }

    #[test]
    fn parse_accepts_both_spellings_of_read_only() {
        assert_eq!(Profile::parse("read-only"), Some(Profile::ReadOnly));
        assert_eq!(Profile::parse("readonly"), Some(Profile::ReadOnly));
        assert_eq!(Profile::parse("nonsense"), None);
    }
}
