# Learning index

_Last updated: 2026-12-13_

## By severity

### Blocker
- [2026-12-13 alert-render-clipping](./2026-12-13-alert-render-clipping.md) — сообщение об исцелении дубликатов обрезалось; 879 тестов и три ревьюера были зелёными

### Major
- [2026-12-13 review-reachability-unchecked](./2026-12-13-review-reachability-unchecked.md) — два «MAJOR» от параллельных ревью-агентов оказались ложными из-за непроверенной достижимости
- [2026-12-13 invariant-backstop-partial-coverage](./2026-12-13-invariant-backstop-partial-coverage.md) — debug-защита инварианта стояла на двух из трёх точек записи, ADR утверждал обратное
- [2026-12-13 debug-assert-test-release-break](./2026-12-13-debug-assert-test-release-break.md) — тест на panic из debug_assert! ломал `cargo test --release` и небезопасно менял глобальный panic hook

### Minor
- [2026-12-13 unrelated-changes-in-fix-commit](./2026-12-13-unrelated-changes-in-fix-commit.md) — несвязанное изменение политики в `fix:` коммите; молча удалило tracked-файл
- [2026-12-13 ratatui-private-api](./2026-12-13-ratatui-private-api.md) — `Paragraph::line_count` приватный в ratatui 0.28
- [2026-12-13 concurrent-edit-during-commit](./2026-12-13-concurrent-edit-during-commit.md) — редактирование файлов во время работы git-committer subagent'а

## By tag

### rust
- [2026-12-13 review-reachability-unchecked](./2026-12-13-review-reachability-unchecked.md)

### crypto

### build
- [2026-12-13 ratatui-private-api](./2026-12-13-ratatui-private-api.md)

### testing
- [2026-12-13 alert-render-clipping](./2026-12-13-alert-render-clipping.md)
- [2026-12-13 debug-assert-test-release-break](./2026-12-13-debug-assert-test-release-break.md)

### ci
- [2026-12-13 debug-assert-test-release-break](./2026-12-13-debug-assert-test-release-break.md)

### clippy

### error-handling

### ownership

### file-handling
- [2026-12-13 review-reachability-unchecked](./2026-12-13-review-reachability-unchecked.md)
- [2026-12-13 invariant-backstop-partial-coverage](./2026-12-13-invariant-backstop-partial-coverage.md)
- [2026-12-13 debug-assert-test-release-break](./2026-12-13-debug-assert-test-release-break.md)

### ratatui
- [2026-12-13 alert-render-clipping](./2026-12-13-alert-render-clipping.md)
- [2026-12-13 ratatui-private-api](./2026-12-13-ratatui-private-api.md)

### tree
- [2026-12-13 review-reachability-unchecked](./2026-12-13-review-reachability-unchecked.md)
- [2026-12-13 invariant-backstop-partial-coverage](./2026-12-13-invariant-backstop-partial-coverage.md)

### code-review
- [2026-12-13 review-reachability-unchecked](./2026-12-13-review-reachability-unchecked.md)
- [2026-12-13 invariant-backstop-partial-coverage](./2026-12-13-invariant-backstop-partial-coverage.md)

### ui
- [2026-12-13 alert-render-clipping](./2026-12-13-alert-render-clipping.md)

### docs
- [2026-12-13 invariant-backstop-partial-coverage](./2026-12-13-invariant-backstop-partial-coverage.md)
- [2026-12-13 unrelated-changes-in-fix-commit](./2026-12-13-unrelated-changes-in-fix-commit.md)

### process
- [2026-12-13 unrelated-changes-in-fix-commit](./2026-12-13-unrelated-changes-in-fix-commit.md)
- [2026-12-13 concurrent-edit-during-commit](./2026-12-13-concurrent-edit-during-commit.md)

### cursor

### autosave

### serde

### clipboard

### password-generator