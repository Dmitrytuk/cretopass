---
date: 2026-12-13
severity: major
status: fixed
tags: [code-review, rust, file-handling, tree]
---

# Два ревью-отчёта выставили «MAJOR» для состояний, недостижимых в production

## Что произошло

Три параллельных агента ревью дали несколько «MAJOR»-замечаний, два из которых
оказались ложными: описанное состояние никогда не достигается в production-коде.

1. **Security-отчёт**: «read-only open (path = None) вызывает save-failure overlay
   и паркует retry/force-quit prompt». На деле: `flush_autosave` делает
   `early return` при `autosave` равном `None` (`src/tree/app_tree/input.rs:56`),
   а ветка выхода ломает `ExitStatus::Saved` без подтверждения сохранения
   (`src/tree/app_tree/loop.rs:245`).

2. **Architecture-отчёт**: «re-key пишет pre-heal файл с дубликатами id, потому
   что `active_vault.node` держит неисцелённый клон». На деле: `open_tree`
   запускается сразу после заполнения `ActiveVaultState`
   (`src/vault/widget/orchestrator/vault.rs`), а `run_tree` перезаписывает
   `active.node` исцелённым корнем на всех путях выхода.

## Корневая причина

Ревью-агенты не проверили достижимость описанного состояния: не грепнули
конструкторы (`path: None` появляется только в тестовом хелпере
`orchestrator/export.rs` и в `ActiveVaultState::new` без единого production
call site) и не протрассировали управляющий поток до проблемного участка.

## Как обнаружено

Ручной синтез отчётов: греп конструкторов и трассировка путей вызова после
того, как отчёты были собраны.

## Исправление

Оба замечания понижены в severity. Код не менялся: состояния действительно
недостижимы.

## Предотвращение

- [x] [doc:mutable] Баг-репорт, утверждающий, что состояние достижимо, должен назвать
  конкретный production call site. Грепать конструкторы и caller'ов перед
  принятием severity. Недостижимый путь — это robustness nit, а не blocker. (→ docs)

## Связанное

- `src/tree/app_tree/input.rs` — `flush_autosave`, early return на `None`
- `src/tree/app_tree/loop.rs` — ветка выхода без autosave
- `src/vault/widget/orchestrator/vault.rs` — open_tree после ActiveVaultState
- `.ai-reviews/review-fix-node-id-uniqueness-2026-12-13.md`

## Инциденты

- 2026-12-13: Два «MAJOR» от параллельных ревью-агентов оказались ложными
  из-за непроверенной достижимости.