---
date: 2026-12-13
severity: major
status: fixed
tags: [testing, ci, file-handling]
---

# Тест на panic из debug_assert! ломал `cargo test --release` и небезопасно менял глобальный panic hook

## Что произошло

Тест `flush_autosave_asserts_unique_ids_before_submitting` (позже перенесён
и переименован в `save_tree_asserts_unique_node_ids_before_writing`) использовал
`catch_unwind` и `expect_err` на `debug_assert!`. В release-сборке assert
компилируется в ничто, поэтому `catch_unwind` возвращает `Ok`, и `cargo test
--release` падает с ошибкой на `expect_err`.

Дополнительно тест менял глобальный panic hook (`std::panic::take_hook` /
`std::panic::set_hook`) без какой-либо сериализации. При параллельном запуске
тестов другой тест мог бы запаниковать в окно, когда hook подавлен — паника
была бы проглочена без вывода.

## Корневая причина

Тест кодировал debug-only поведение (`debug_assert!` → panic), но не был
ограничен `#[cfg(debug_assertions)]`. Глобальный panic hook — ресурс уровня
процесса; его замена без `Mutex` небезопасна при `--test-threads > 1`.

## Как обнаружено

Синтез ревью обратил внимание, что тест полагается на `debug_assert!` и что
hook swap безусловный.

## Исправление

1. Тест перенесён в `src/file_handling/file_process.rs` и помечен
   `#[cfg(debug_assertions)]`.
2. Добавлен `static PANIC_HOOK_LOCK: std::sync::Mutex<()>` — тест захватывает
   блокировку на время замены hook'а.
3. Добавлена проверка `!path.exists()` после ожидаемой паники:
   assert должен сработать до записи.

## Предотвращение

- [x] [doc:mutable] Тесты, проверяющие панику от `debug_assert!`, должны быть
  `#[cfg(debug_assertions)]` и сериализовать глобальный panic hook. (→ docs)
- [x] [ci] Прогонять `cargo test --release` минимум один раз на каждой ветке. (→ roadmap)

## Связанное

- `src/file_handling/file_process.rs:573-614` — `PANIC_HOOK_LOCK`,
  `save_tree_asserts_unique_node_ids_before_writing`
- `docs/adr/0028-node-id-uniqueness.md`

## Инциденты

- 2026-12-13: Тест на `debug_assert!` panic без `#[cfg(debug_assertions)]`
  и без сериализации panic hook'а. Исправлено gating'ом и `Mutex`.