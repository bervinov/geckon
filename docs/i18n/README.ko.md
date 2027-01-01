<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../img/logo.dark.svg">
  <img alt="" src="../img/logo.light.svg" width="110">
</picture></p>

<h1 align="center">geckon</h1>

<p align="center"><b>Docker 프로젝트를 모두 켜 두세요. 쓰지 않는 프로젝트는 잠들고 메모리를 돌려줍니다.</b><br>
다음 요청이 오면 깨어나 멈췄던 곳에서 이어집니다.<br>
Apple Silicon Mac을 위한 무료 오픈 소스 프로그램입니다. Docker Desktop과 OrbStack 대신 쓸 수 있습니다.</p>

<p align="center"><a href="https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg"><b>Mac용 다운로드</b></a> · <a href="https://geckon.io">geckon.io</a></p>

<p align="center"><a href="../../README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.ja.md">日本語</a> · 한국어 · <a href="README.ru.md">Русский</a></p>

<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../img/hero.dark.svg">
  <img alt="프로젝트 네 개가 켜져 있습니다. shop.localhost로 온 요청이 shop을 깨웠습니다. 나머지 세 개는 잠들어 있고 메모리는 디스크에 있습니다." src="../img/hero.light.svg" width="800">
</picture></p>

| 2,704 → 795 MB | 0.15-0.5초 | 35 MB | 무료 |
|:---:|:---:|:---:|:---:|
| 샘플 프로젝트 네 개의 메모리, 깨어 있을 때와 잠들었을 때 | 오래 잠든 뒤의 첫 응답 | 앱 전체 다운로드 크기 | 개인도 회사도 |

*2026년 12월 Mac 한 대(M4 Pro, 24 GB, macOS 27.0.1)에서 [측정](../sleep.md#how-long-the-first-answer-takes)했습니다. Mac이 매우 바쁠 때 첫 응답은 보통 2초, 가장 길게는 6초 걸렸습니다.*

## 왜 필요한가

프로젝트를 여러 개 켜 두고 실제로는 하나만 쓰는 경우가 많습니다. 나머지는 하루 종일 메모리를 차지합니다. geckon은 15분 동안 쓰지 않은 프로젝트를 동결하고 메모리를 거의 모두 디스크로 옮깁니다. 다음 요청이 오면 깨웁니다. 다시 시작하는 것이 아니어서 프로그램이 메모리에 두었던 내용이 그대로 남아 있습니다.

<p align="center"><img alt="터미널 녹화: 프로젝트 네 개가 켜져 있고 2,704 MB를 씁니다. 잠들면 795 MB가 남습니다. shop.localhost로 보낸 요청은 0.25초 만에 응답을 받고, 이 프로젝트만 다시 깨어납니다." src="../demo.svg" width="760"></p>

## 설치

**[geckon.dmg 다운로드](https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg)** 후 앱을 응용 프로그램 폴더로 옮기고 그곳에서 여세요. **Start**를 누르고 **Set up docker**를 누른 다음 새 터미널 창을 여세요.

```sh
docker compose up -d   # 내 프로젝트에서, 평소처럼
```

터미널에서 설치할 수도 있습니다.

```sh
curl -fsSL https://raw.githubusercontent.com/bervinov/geckon/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
geckon start
geckon use             # docker 명령이 geckon을 쓰게 하기
```

Apple Silicon(M1 이상), macOS 15 이상, 디스크 여유 공간 3 GB가 필요합니다. 관리자 암호도 계정도 필요 없습니다. 지금 쓰는 Docker를 그대로 둔 채 써 볼 수 있습니다. geckon은 자기 데이터만 쓰고 나머지는 건드리지 않습니다. 같은 프로젝트는 먼저 기존 Docker에서 멈추세요. 두 Docker가 같은 포트를 열 수는 없습니다.

> **초기 버전입니다.** 지금까지 Mac 한 대(M4 Pro, 24 GB, macOS 27)에서만 시험했습니다. 다른 Apple Silicon Mac과 macOS 15, 26에서도 작동할 것으로 보이지만, 그곳에서 컨테이너를 실행해 본 사람은 아직 없습니다. 다시 만들 수 없는 데이터는 꼭 백업하세요.

## 기능

- **프로젝트마다 따로 잠듭니다.** 포트나 주소로 온 요청, `docker exec`, `docker compose`, 프로젝트 파일 수정이 프로젝트를 깨웁니다. 봇, 터널, 예약 작업은 계속 실행됩니다. [잠자기](../sleep.md)
- **늘 쓰던 `docker`.** 작은 Linux 가상 머신에서 일반 Docker Engine이 실행되므로 `docker` 명령과 Compose를 [평소처럼](../moving.md#what-works-as-usual) 쓸 수 있습니다.
- **포트 번호 대신 주소.** `http://shop.localhost`가 `shop` 프로젝트를 엽니다. [`https://`](../addresses.md#https)도 되고 [휴대폰에서도](../addresses.md#from-your-phone) 열 수 있습니다.
- **파일은 늘 최신입니다.** Mac에서 파일을 저장하면 바로 다음 요청부터 새 내용을 읽습니다. [예외는 다섯 가지](../files.md#an-edit-is-there-before-the-next-request)입니다.
- **어떤 컨테이너에서든 셸.** 이미지에 아무것도 없어도 [`geckon debug`](../inside.md)가 자기 도구를 가져옵니다.
- **창은 원할 때만.** 잠든 프로젝트, 로그, 돌려받은 메모리를 보여 줍니다. [창](../window.md)
- **통계를 보내지 않습니다.**

## 한계

- Apple Silicon만 지원하며, 지금까지 M4 Pro에서만 써 봤습니다.
- 정전이 되어도 데이터베이스는 온전해야 하지만 마지막 순간에 쓴 데이터는 잃을 수 있습니다. [자세히](../speed.md#about-fsync)
- Intel 이미지는 QEMU로 실행되어 느립니다. [더 빠른 방법](../settings.md#images-for-intel)은 아직 새로워서 기본으로 꺼져 있습니다.
- Kubernetes가 없고, Linux 가상 머신을 따로 만들 수 없으며, 컨테이너에서 Mac의 GPU를 쓸 수 없습니다.
- 직접 만든 프로그램 안에 숨은 타이머는 geckon이 알아볼 수 없습니다. 그런 프로젝트에는 `geckon.sleep: "off"` 레이블을 붙이세요.

[모든 한계](../limits.md) · [다른 도구와 비교](../comparison.md) · [모든 문서](../README.md)(영어)

*Claude(AI)가 번역했고 아직 원어민이 확인하지 않았습니다. 잘못된 부분이 있으면 [알려 주세요](https://github.com/bervinov/geckon/issues/new/choose). 내용이 다를 때는 [영어 README](../../README.md)를 기준으로 합니다.*
