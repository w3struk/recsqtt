# Документация reCSQTT

## О проекте

- Сайт на [Mintlify](https://mintlify.com), страницы — `.mdx` с frontmatter `title` и `description`.
- Конфигурация навигации — `docs.json`, проверка — `npx mintlify broken-links` из `docs/`.
- Язык документации — русский. Названия кнопок, полей и вкладок — как в интерфейсе.
- Внутренние материалы (`superpowers/`, `AGENTS.md`) исключены через `.mintignore` и не публикуются.

## Источники правды

- Поведение панели — `rust-server/web/panel/**` и `rust-server/web_panel/*.rs`.
- Поведение Android-клиента — `app/src/main/java/com/csqtt/client/**`.
- Установка и обслуживание — `scripts/install.sh`, `docker/README.md`, `INSTALL.md`.
- Архитектура и контракты — `ARCHITECTURE.md`.
- Сборка, CI и provenance — `BUILDING.md`.

Не документируйте планы и спеки из `docs/superpowers/` как текущее поведение: часть из них описывает будущие изменения.

## Правила

- Проверяйте утверждения по коду; не переносите маркетинговые формулировки.
- Не обещайте IPv6, ARM-сервер, ручные профили или глобальный fallback VK-токена: их нет.
- Ссылки на страницы — от корня (`/panel/clients`), без `.mdx`.
- Для пошаговых сценариев используйте `<Steps>`, для предупреждений — `<Warning>`, для подсказок — `<Note>`.
- Новую страницу добавляйте в `navigation.groups[].pages` в `docs.json`.
- После правок запускайте:

```bash
cd docs
npx mintlify broken-links --check-redirects
npx mintlify validate
npx mintlify dev --no-open   # локальный предпросмотр на http://localhost:3000
```
