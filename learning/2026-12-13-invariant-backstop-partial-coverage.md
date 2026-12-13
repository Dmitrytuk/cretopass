---
date: 2026-12-13
severity: major
status: fixed
tags: [file-handling, tree, testing, docs, code-review]
---

# Debug-защита инварианта уникальности id стояла на двух из трёх точек записи, а ADR утверждал обратное

## Что произошло

Функциональность добавляла `debug_assert!(root.ids_are_unique(), ...)` в двух
местах: автозапись при выходе (`src/tree/app_tree/input.rs`) и при закрытии
(`src/tree/app_tree/loop.rs`). ADR 0028 утверждал: «chokepoint, через который
проходит каждый коммиченный корень перед записью». На деле `save_tree_cancellable`
вызывается напрямую из трёх путей: автозапись (через `Autosave`),
импорт (`orchestrator/import.rs`) и re-key (`orchestrator/vault.rs`), а также
из share (`file_handling/share.rs`). Импорт и re-key минуют оба assert'а —
а импорт как раз и породил issue #7.

## Корневая причина

Не были перечислены все точки записи перед размещением инварианта. Grep вызова
`save_tree` показал бы импорт, re-key и share как прямых вызывающих. Ориентация
на «UI-швы» (autosave seams) вместо «функции, через которую идут все данные».

## Как обнаружено

Ручной синтез ревью: `grep 'save_tree('` по `src/` показал вызовы в
`orchestrator/import.rs:51`, `orchestrator/vault.rs:74`, и `share.rs:101`,
которые не проходят через UI assert'ы.

## Исправление

1. Один `debug_assert!` наверху `save_tree_cancellable` в
   `src/file_handling/file_process.rs:239-248`, перед `encrypt_node`.
2. Обе копии в UI-швах удалены.
3. ADR 0028 уточнён: защита стоит «на каждом сохранении существующего дерева»,
   с оговоркой про `create_secret_file`.

## Предотвращение

- [x] [doc:mutable] Инвариантный backstop должен размещаться в самой узкой функции, через
  которую проходят ВСЕ записи. Перечислить все write-пути (grep по
  save/write-функциям) перед формулировкой гарантии. (→ docs)
- [x] [doc:mutable] Документационное утверждение о «chokepoint» должно быть привязано к
  конкретной функции. (→ docs)

## Связанное

- `src/file_handling/file_process.rs` — `save_tree_cancellable`
- `src/vault/widget/orchestrator/import.rs:51` — прямой вызов `save_tree`
- `src/vault/widget/orchestrator/vault.rs:74` — прямой вызов `save_tree`
- `src/file_handling/share.rs:101` — прямой вызов `save_tree`
- `docs/adr/0028-node-id-uniqueness.md`

## Инциденты

- 2026-12-13: `debug_assert!` на двух UI-швах вместо `save_tree_cancellable`;
  импорт и re-key минули защиту. Исправлено единым assert'ом в чокпойнте.