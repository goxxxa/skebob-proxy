# skebob-proxy (`claude-strip-proxy`)

Лёгкий HTTP-прокси на Rust, который перехватывает запросы к API и урезает лишнюю нагрузку из запросов Claude Desktop для экономии токенов.

## Что делает прокси

При получении JSON-запроса прокси модифицирует тело перед отправкой на апстрим:

1. **Заменяет системный промпт**: если в теле запроса есть поле `system`, оно заменяется на `"You are a helpful assistant."`.
2. **Удаляет встроенные инструменты**: из массива `tools` исключаются `artifacts`, `repl`, `web_search` и `web_fetch` (пользовательские MCP-инструменты остаются нетронутыми).
3. **Потоковая передача**: ответ от апстрима передаётся клиенту в потоковом режиме без буферизации.

## Параметры по умолчанию

Заданы в [`src/main.rs`](src/main.rs):

- **Адрес прослушивания**: `127.0.0.1:15725` (`LISTEN_ADDR`)
- **Апстрим**: `http://127.0.0.1:15721` (`UPSTREAM_URL`)
- **Вырезаемые инструменты**: `artifacts`, `repl`, `web_search`, `web_fetch` (`BLOAT_TOOLS`)

## Запуск

### Вариант 1: Готовый бинарник (Windows)

1. Скачайте `claude-strip-proxy-windows-x86_64.exe` со страницы **Releases** в репозитории.
2. Запустите файл из терминала:

```powershell
.\claude-strip-proxy-windows-x86_64.exe
```

### Вариант 2: Из исходников

Требуется установленный [Rust](https://www.rust-lang.org/tools/install) (toolchain `stable`).

```bash
# Сборка и запуск в режиме разработки
cargo run

# Либо сборка оптимизированного релизного бинарника
cargo build --release
./target/release/claude-strip-proxy
```

После запуска в консоли появится сообщение:

```text
Strip proxy listening on http://127.0.0.1:15725 -> http://127.0.0.1:15721
```

Направьте клиент на `http://127.0.0.1:15725` вместо `http://127.0.0.1:15721`.

## Разработка и CI/CD

- [`.github/workflows/ci.yml`](.github/workflows/ci.yml) — проверка форматирования (`cargo fmt`), линтер (`cargo clippy`) и тесты (`cargo test`) на каждый `push` в `main`/`master` и `pull_request`.
- [`.github/workflows/release.yml`](.github/workflows/release.yml) — автоматическая сборка `claude-strip-proxy-windows-x86_64.exe` и публикация GitHub Release при пуше тега вида `v*` (например, `v0.1.0`) или ручном запуске через **Actions**.
