<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../img/logo.dark.svg">
  <img alt="" src="../img/logo.light.svg" width="110">
</picture></p>

<h1 align="center">geckon</h1>

<p align="center"><b>Docker プロジェクトは全部起動したままに。使っていないものは眠り、メモリを返します。</b><br>
次のリクエストで目を覚まし、同じところから動き続けます。<br>
Apple シリコン搭載 Mac のための無料のオープンソースソフトウェア。Docker Desktop や OrbStack の代わりに使えます。</p>

<p align="center"><a href="https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg"><b>Mac 版をダウンロード</b></a> · <a href="https://geckon.io">geckon.io</a></p>

<p align="center"><a href="../../README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · 日本語 · <a href="README.ko.md">한국어</a> · <a href="README.ru.md">Русский</a></p>

<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../img/hero.dark.svg">
  <img alt="4 つのプロジェクトが起動しています。shop.localhost へのリクエストで shop が目を覚ましました。ほかの 3 つは眠っていて、そのメモリはディスクにあります。" src="../img/hero.light.svg" width="800">
</picture></p>

| 2,704 → 795 MB | 0.15-0.5 秒 | 35 MB | 無料 |
|:---:|:---:|:---:|:---:|
| サンプルプロジェクト 4 つのメモリ、起動中と睡眠中 | 長く眠った後の最初の応答 | アプリ全体のダウンロードサイズ | 個人でも仕事でも |

*2026 年 12 月に 1 台の Mac（M4 Pro、24 GB、macOS 27.0.1）で[測定](../sleep.md#how-long-the-first-answer-takes)。Mac がとても忙しいときは、最初の応答に通常 2 秒、最長で 6 秒かかりました。*

## なぜ必要か

いくつものプロジェクトを起動したまま、実際に使っているのは 1 つだけ、ということはよくあります。残りは一日中メモリを占有します。geckon は 15 分間使われなかったプロジェクトを凍結し、そのメモリのほぼすべてをディスクに移します。次のリクエストで目を覚まします。再起動はしないので、プログラムがメモリに置いていたものはそのまま残っています。

<p align="center"><img alt="ターミナルの録画：4 つのプロジェクトが起動中で 2,704 MB を使っています。眠ると 795 MB になります。shop.localhost へのリクエストには 0.25 秒で応答があり、目を覚ましたのはこのプロジェクトだけです。" src="../demo.svg" width="760"></p>

## インストール

**[geckon.dmg をダウンロード](https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg)** し、アプリを「アプリケーション」フォルダにドラッグして、そこから開きます。**Start** を押し、次に **Set up docker** を押します。そのあと新しいターミナルウィンドウを開きます。

```sh
docker compose up -d   # 自分のプロジェクトで、いつもどおり
```

ターミナルからもインストールできます。

```sh
curl -fsSL https://raw.githubusercontent.com/bervinov/geckon/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
geckon start
geckon use             # docker コマンドの接続先を geckon にする
```

必要なのは Apple シリコン（M1 以降）、macOS 15 以降、3 GB の空きディスク容量です。管理者パスワードもアカウントもいりません。今使っている Docker を残したまま試せます。geckon は自分のデータだけを使い、ほかには触りません。同じプロジェクトは、先に今の Docker で停止してください。2 つの Docker が同じポートを開くことはできません。

> **これは初期バージョンです。** これまでに 1 台の Mac（M4 Pro、24 GB、macOS 27）でしか試していません。Apple シリコン搭載のほかの Mac や macOS 15、26 でも動くはずですが、そこでコンテナを動かした人はまだいません。作り直せないデータは必ずバックアップしてください。

## できること

- **プロジェクトごとに眠る。** ポートやアドレスへのリクエスト、`docker exec`、`docker compose`、プロジェクトのファイルの編集で目を覚まします。ボット、トンネル、定期実行は動き続けます。[スリープ](../sleep.md)
- **いつもの `docker`。** 中身は、小さな Linux 仮想マシンで動く通常の Docker Engine です。`docker` コマンドと Compose は[いつもどおり](../moving.md#what-works-as-usual)使えます。
- **ポート番号の代わりにアドレス。** `http://shop.localhost` でプロジェクト `shop` が開きます。[`https://`](../addresses.md#https) も使え、[スマートフォンから](../addresses.md#from-your-phone)開くこともできます。
- **ファイルはいつも最新。** Mac でファイルを保存すると、直後のリクエストから新しい内容が読まれます。[例外は 5 つ](../files.md#an-edit-is-there-before-the-next-request)あります。
- **どのコンテナでもシェル。** イメージに何も入っていなくても、[`geckon debug`](../inside.md) が自分のツールを持ち込みます。
- **ウィンドウは使っても使わなくても。** 眠っているプロジェクト、ログ、Mac に戻ったメモリの量がわかります。[ウィンドウ](../window.md)
- **統計情報は送りません。**

## 制限

- Apple シリコンのみ。これまでに試したのは M4 Pro だけです。
- 停電のあともデータベースは壊れないはずですが、直前に書き込んだデータは失われることがあります。[詳細](../speed.md#about-fsync)
- Intel 用イメージは QEMU で動くため遅くなります。[もっと速い方法](../settings.md#images-for-intel)は新しいため、初期設定ではオフです。
- Kubernetes はありません。Linux の仮想マシンを別に作ることもできません。コンテナから Mac の GPU は使えません。
- 自作のプログラムの中に隠れたタイマーは geckon にはわかりません。そのようなプロジェクトにはラベル `geckon.sleep: "off"` を付けてください。

[すべての制限](../limits.md) · [ほかのツールとの比較](../comparison.md) · [すべてのドキュメント](../README.md)（英語）

*Claude（AI）による翻訳で、母語話者の確認はまだ受けていません。間違いがあれば[お知らせください](https://github.com/bervinov/geckon/issues/new/choose)。内容が異なる場合は[英語の README](../../README.md) を正とします。*
