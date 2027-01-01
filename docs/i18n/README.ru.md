<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../img/logo.dark.svg">
  <img alt="" src="../img/logo.light.svg" width="110">
</picture></p>

<h1 align="center">geckon</h1>

<p align="center"><b>Держите поднятыми все свои проекты Docker. Те, что простаивают, засыпают и отдают память.</b><br>
Следующий запрос их будит, и они продолжают с того же места.<br>
Бесплатная замена Docker Desktop и OrbStack с открытым кодом, для Mac с Apple Silicon.</p>

<p align="center"><a href="https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg"><b>Скачать для Mac</b></a> · <a href="https://geckon.io">geckon.io</a></p>

<p align="center"><a href="../../README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.ko.md">한국어</a> · Русский</p>

<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../img/hero.dark.svg">
  <img alt="Подняты четыре проекта. Запрос на shop.localhost разбудил shop. Остальные три спят, их память на диске." src="../img/hero.light.svg" width="800">
</picture></p>

| 2 704 → 795 МБ | 0,15-0,5 с | 35 МБ | бесплатно |
|:---:|:---:|:---:|:---:|
| память четырёх пробных проектов: работают и спят | первый ответ после долгого сна | скачать программу целиком | и дома, и на работе |

*[Измерено](../sleep.md#how-long-the-first-answer-takes) на одном Mac (M4 Pro, 24 ГБ, macOS 27.0.1) в декабре 2026. Если Mac сильно занят, первый ответ приходит обычно через 2 с, в худшем случае через 6 с.*

## Зачем

Обычно поднято несколько проектов, а работаете вы с одним. Остальные весь день держат память. Если проектом 15 минут никто не пользовался, geckon замораживает его и уносит почти всю его память на диск. Следующий запрос его будит. Ничего не перезапускается, и всё, что программы держали в памяти, остаётся на месте.

<p align="center"><img alt="Запись в Терминале: подняты четыре проекта, занято 2 704 МБ. Они засыпают, остаётся 795 МБ. Запрос на shop.localhost получает ответ за 0,25 с, и просыпается только этот проект." src="../demo.svg" width="760"></p>

## Установка

**[Скачайте geckon.dmg](https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg)**, перетащите программу в «Программы» и откройте её там. Нажмите **Start**, потом **Set up docker**. Теперь откройте новое окно Терминала:

```sh
docker compose up -d   # в своём проекте, как обычно
```

То же самое в Терминале:

```sh
curl -fsSL https://raw.githubusercontent.com/bervinov/geckon/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
geckon start
geckon use             # направить команду docker в geckon
```

Нужны Apple Silicon (M1 или новее), macOS 15 или новее и 3 ГБ свободного места. Ни пароля администратора, ни регистрации. Попробовать можно рядом с тем Docker, который у вас сейчас: у geckon свои данные, чужих он не трогает. Сам проект сначала остановите в прежнем Docker: двум Docker не открыть один и тот же порт.

> **Это ранняя версия**, пока проверенная на одном Mac (M4 Pro, 24 ГБ, macOS 27). На других Mac с Apple Silicon, на macOS 15 и 26 она тоже должна работать, но контейнеров там ещё никто не запускал. Храните копии всего, что нельзя восстановить.

## Что он умеет

- **Каждый проект спит сам по себе.** Будят его запрос на порт или адрес, `docker exec`, `docker compose` и правка его файлов. Боты, туннели и расписания продолжают работать. [Сон](../sleep.md)
- **Тот же `docker`.** Внутри обычный Docker Engine в маленькой виртуальной машине Linux, поэтому команда `docker` и Compose [работают как обычно](../moving.md#what-works-as-usual).
- **Адреса вместо номеров портов.** `http://shop.localhost` открывает проект `shop`. Можно и по [`https://`](../addresses.md#https), и [с телефона](../addresses.md#from-your-phone).
- **Свежие файлы.** Сохраните файл на Mac, и следующий же запрос получит новый, есть [пять исключений](../files.md#an-edit-is-there-before-the-next-request).
- **Командная строка в любом контейнере.** [`geckon debug`](../inside.md) приносит свои инструменты, даже если в образе их нет.
- **Окно, если оно нужно.** В нём видно, кто спит, журналы и сколько памяти вернулось. [Окно](../window.md)
- **Никакой статистики.**

## Ограничения

- Только Apple Silicon, и пока проверено лишь на M4 Pro.
- После отключения питания база должна остаться целой, но последние мгновения могут пропасть. [Подробнее](../speed.md#about-fsync)
- Образы для Intel идут через QEMU, это медленно. [Быстрый способ](../settings.md#images-for-intel) новый и потому выключен.
- Нет Kubernetes, нет машин Linux, контейнерам недоступен графический процессор Mac.
- Таймер, спрятанный внутри вашей программы, geckon не видит. Такому проекту поставьте метку `geckon.sleep: "off"`.

[Все ограничения](../limits.md) · [сравнение с другими](../comparison.md) · [вся документация](../README.md), на английском

*Перевёл Claude, это ИИ. Если что-то звучит не так, [напишите нам](https://github.com/bervinov/geckon/issues/new/choose). Если тексты расходятся, верен [английский README](../../README.md).*
