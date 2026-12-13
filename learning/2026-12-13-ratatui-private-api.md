---
date: 2026-12-13
severity: minor
status: fixed
tags: [ratatui, build]
---

# `Paragraph::line_count` приватный в ratatui 0.28 — нельзя опираться на unstable API для расчёта раскладки

## Что произошло

При попытке вычислить высоту alert-карточки через
`paragraph.line_count(inner_width)` компиляция упала:
`error[E0624]: method `line_count` is private`
(`ratatui-0.28.1/src/widgets/paragraph.rs:314`,
`#[instability::unstable(feature = "rendered-line-info")]`).
Это unstable-фича ratatui, недоступная без явного feature-флага.

Первая ручная замена (жадный перенос) споткнулась о
`clippy::unused_assignments` (`used = 0` тут же перезаписан).

## Корневая причина

Использование unstable/приватного API ratatui без проверки его статуса.
Библиотека явно пометила метод как unstable; полагаться на него нельзя.

## Как обнаружено

Ошибка компиляции `cargo build`.

## Исправление

Ручная функция `message_rows` / `line_rows` в `src/theming/alert.rs`,
реализующая жадный перенос слов независимо от ratatui. Подсчитываются
символы, а не display-ширины, чего достаточно для alert-текстов
(обычные предложения и пути).

## Предотвращение

- [x] [doc:mutable] Не вычислять размер TUI-раскладки через приватный/unstable API ratatui.
  Либо считать перенос вручную, либо измерять рендерингом в `TestBackend`. (→ нет правила: правило слишком специфично для одного крейта и одной версии; не помещается в общие секции rust_coding_rules.md. Урок зафиксирован в этом файле.)
- [x] [doc:mutable] Проверять статус фичи (stable/unstable/private) перед использованием
  метода внешнего крейта, отсутствующего в публичной документации. (→ нет правила: то же.)

## Связанное

- `src/theming/alert.rs:60-61` — комментарий о нестабильности `line_count`
- `src/theming/alert.rs:81-130` — `message_rows`, `line_rows`

## Инциденты

- 2026-12-13: Попытка использовать `Paragraph::line_count` (private/unstable
  в ratatui 0.28). Заменено ручным жадным переносом.