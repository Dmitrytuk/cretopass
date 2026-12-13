---
date: 2026-12-13
severity: minor
status: fixed
tags: [process, docs]
---

# Несвязанное изменение политики вкоммичено в `fix:` коммит и молча убрало tracked-файл, от которого зависели три документа

## Что произошло

Коммит с исправлением уникальности id также добавил `/project-planning` в
`.gitignore` и удалил tracked-файл `project-planning/project-roadmap.mw`.
Три файла в репозитории читали и писали этот tracked-файл:
`AGENTS.md`, `.opencode/agents/roadmap-tracker.md` и
`.opencode/agents/lesson-executor.md`. Изменение было обращено через
`git reset --soft HEAD~1` до пуша, и планировочное изменение выделено в
отдельный `chore:` коммит с обновлением всех трёх документов.

## Корневая причина

Нарушение правила «одно логическое изменение — один коммит». Изменение того,
что трекается/игнорируется, было смешано с исправлением фичи.

## Как обнаружено

Ручной синтез ревью: заметил, что коммит трогает `.gitignore` и удаляет
tracked-файл, не связанный с фичей.

## Исправление

- `git reset --soft HEAD~1`, перекоммит: только исправление уникальности id в
  первом коммите.
- Второй коммит (`chore:`): `/project-planning` в `.gitignore` + обновление
  `AGENTS.md`, `roadmap-tracker.md`, `lesson-executor.md` с пометкой, что
  roadmap — локальный файл и не коммитится.
- Удаление tracked-файла `project-planning/project-roadmap.mw` из индекса.

## Предотвращение

- [x] [doc:mutable] Одно логическое изменение — один коммит. Изменения в том, что
  трекается/игнорируется, идут в `chore:` коммите и должны обновлять все
  документы, читающие затронутый файл, в том же коммите. (→ docs)
- [x] [doc:mutable] Перед коммитом проверять diff на наличие файлов, не связанных с
  назначением ветки. (→ docs)

## Связанное

- `.gitignore:21` — `/project-planning`
- `AGENTS.md`
- `.opencode/agents/roadmap-tracker.md`
- `.opencode/agents/lesson-executor.md`

## Инциденты

- 2026-12-13: Изменение `.gitignore` и удаление tracked roadmap в `fix:`
  коммите. Обращено до пуша; выделено в `chore:`.