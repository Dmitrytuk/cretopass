---
date: 2026-12-13
severity: blocker
status: fixed
tags: [ratatui, testing, ui]
---

# Сообщение об исцелении дубликатов обрезалось на любой ширине терминала, а 879 тестов, clippy и три ревьюера были зелёными

## Что произошло

`MSG_HEAL_DUPLICATE_IDS` (132 символа) отображался через `render_alert` в
`src/theming/alert.rs`. Карточка строилась через `Paragraph::new(...)` **без**
`.wrap(...)`, внутри `centered_overlay` размером `area.width * 3/5` на 5 строк.
При 80×24 внутренняя ширина — 46 колонок, поэтому пользователь видел
`Repaired 2 entries that had conflicting identi`, а заверение «сохранение
автоматическое» не появлялось ни на одной ширине терминала (даже 220 колонок:
внутренняя ширина 118 < 132).

## Корневая причина

Единственный тест рендеринга `both_kinds_draw_the_message_and_title` использовал
5-символьное сообщение `"saved"` на `TestBackend(60, 20)` и проверял только
`text.contains("saved")`. Три параллельных ревью-агента оценили это как
незначительное. Только ручной синтез прочитал `alert.rs` и отрендерил реальное
сообщение в `TestBackend`, чтобы доказать обрезание.

## Как обнаружено

Ручной синтез после трёх параллельных ревью (никто не зажёгся). Синтезирующий
агент прочитал `alert.rs`, увидел отсутствие `Wrap`, отрендерил реальную строку
и получил обрезанный вывод.

## Исправление

1. `Paragraph::wrap(Wrap { trim: true })` в `render_alert`.
2. Высота карточки вычисляется из обёрнутых строк через `message_rows`/`line_rows`
   (ручной жадный перенос, потому что `Paragraph::line_count` приватный в
   ratatui 0.28).
3. Сообщение сокращено (132 → 96 символов): заменено `{n} {entries} that had
   conflicting identities` на `{n} {entries} with conflicting identities`.
4. Добавлен тест `a_long_message_wraps_and_stays_fully_visible` (80×24),
   проверяющий хвост сообщения `"saving is automatic"`.
5. Добавлен тест `the_heal_notice_is_drawn_on_the_first_frame` в
   `src/tree/app_tree/tests/render.rs` через `ui()` первого кадра.

## Предотвращение

- [x] [doc:mutable] Любое изменение пользовательской строки или раскладки должно иметь
  render-тест на минимальном поддерживаемом терминале (80×24), который
  проверяет КОНЕЦ сообщения, а не только ключевое слово. (→ docs)
- [x] [doc:mutable] Читать код рендерера перед тем, как доверять длинной строке: ограничения
  общего рендерера (здесь: отсутствие `Wrap`) невидимы с места вызова. (→ docs)

## Связанное

- `src/theming/alert.rs` — `render_alert`, `message_rows`, `line_rows`
- `src/theming/texts.rs` — `MSG_HEAL_DUPLICATE_IDS`, `MSG_HEAL_DUPLICATE_IDS_READ_ONLY`
- `docs/adr/0028-node-id-uniqueness.md`

## Инциденты

- 2026-12-13: Сообщение об исцелении дубликатов обрезалось; исправлено через
  `Wrap`, динамическую высоту карточки и render-тест на 80×24.