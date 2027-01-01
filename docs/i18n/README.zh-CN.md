<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../img/logo.dark.svg">
  <img alt="" src="../img/logo.light.svg" width="110">
</picture></p>

<h1 align="center">geckon</h1>

<p align="center"><b>让所有 Docker 项目一直开着。闲置的项目会睡眠，把内存还给 Mac。</b><br>
下一个请求会唤醒它们，程序从原来的地方继续运行。<br>
适用于 Apple 芯片 Mac 的免费开源工具，可以替代 Docker Desktop 和 OrbStack。</p>

<p align="center"><a href="https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg"><b>下载 Mac 版</b></a> · <a href="https://geckon.io">geckon.io</a></p>

<p align="center"><a href="../../README.md">English</a> · 简体中文 · <a href="README.ja.md">日本語</a> · <a href="README.ko.md">한국어</a> · <a href="README.ru.md">Русский</a></p>

<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../img/hero.dark.svg">
  <img alt="四个项目都开着。对 shop.localhost 的请求唤醒了 shop。其余三个在睡眠，它们的内存在磁盘上。" src="../img/hero.light.svg" width="800">
</picture></p>

| 2,704 → 795 MB | 0.15-0.5 秒 | 35 MB | 免费 |
|:---:|:---:|:---:|:---:|
| 四个示例项目运行时和睡眠时的内存 | 长时间睡眠后的首次响应 | 整个应用的下载大小 | 个人和公司都免费 |

*2026 年 12 月在一台 Mac（M4 Pro，24 GB，macOS 27.0.1）上[测得](../sleep.md#how-long-the-first-answer-takes)。Mac 非常繁忙时，首次响应通常需要 2 秒，最长 6 秒。*

## 为什么

你可能同时开着好几个项目，却只在用其中一个，其余的整天占着内存。一个项目 15 分钟没有人使用，geckon 就会冻结它，并把它几乎全部的内存移到磁盘上。下一个请求会唤醒它。程序不会重启，所以它们保存在内存里的内容都还在。

<p align="center"><img alt="终端录像：四个项目都开着，占用 2,704 MB。它们睡眠后还剩 795 MB。对 shop.localhost 的请求在 0.25 秒内得到回答，只有这个项目重新醒来。" src="../demo.svg" width="760"></p>

## 安装

**[下载 geckon.dmg](https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg)**，把应用拖到“应用程序”文件夹，从那里打开。先点 **Start**，再点 **Set up docker**，然后打开一个新的终端窗口：

```sh
docker compose up -d   # 在你的项目里，和平时一样
```

也可以在终端里安装：

```sh
curl -fsSL https://raw.githubusercontent.com/bervinov/geckon/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
geckon start
geckon use             # 让 docker 命令使用 geckon
```

需要 Apple 芯片（M1 或更新）、macOS 15 或更高版本，以及 3 GB 可用磁盘空间。不需要管理员密码，也不需要账号。可以和你现有的 Docker 并存：geckon 只使用自己的数据，不会改动其他东西。同一个项目请先在原来的 Docker 里停掉：两个 Docker 不能打开同一个端口。

> **这是早期版本**，目前只在一台 Mac（M4 Pro，24 GB，macOS 27）上测试过。其他 Apple 芯片的 Mac 以及 macOS 15 和 26 应该也能运行，但还没有人在上面运行过容器。无法重新生成的数据请做好备份。

## 功能

- **每个项目单独睡眠。** 对端口或地址的请求、`docker exec`、`docker compose`，或者修改项目的文件，都会唤醒项目。机器人、隧道和定时任务会继续运行。[睡眠](../sleep.md)
- **还是原来的 `docker`。** 里面是运行在小型 Linux 虚拟机中的标准 Docker Engine，所以 `docker` 命令和 Compose [照常使用](../moving.md#what-works-as-usual)。
- **用地址代替端口号。** `http://shop.localhost` 打开项目 `shop`。也可以用 [`https://`](../addresses.md#https)，还可以[在手机上打开](../addresses.md#from-your-phone)。
- **文件总是最新的。** 在 Mac 上保存文件后，紧接着的请求就会读到新内容，但有[五种例外](../files.md#an-edit-is-there-before-the-next-request)。
- **任何容器里都有 shell。** [`geckon debug`](../inside.md) 自带工具，镜像里什么都没有也可以。
- **窗口可用可不用。** 它显示哪些项目在睡眠、日志，以及还给 Mac 的内存。[窗口](../window.md)
- **不收集统计数据。**

## 限制

- 仅支持 Apple 芯片，目前只在 M4 Pro 上试过。
- 断电后数据库应该完好，但最后一刻写入的数据可能会丢失。[详情](../speed.md#about-fsync)
- Intel 镜像通过 QEMU 运行，速度较慢。[更快的方式](../settings.md#images-for-intel)还很新，默认关闭。
- 没有 Kubernetes，不能另外创建 Linux 虚拟机，容器里不能使用 Mac 的 GPU。
- geckon 无法识别藏在你自己程序里的定时器。请给这样的项目加上标签 `geckon.sleep: "off"`。

[全部限制](../limits.md) · [与其他工具的比较](../comparison.md) · [全部文档](../README.md)（英文）

*由 Claude（AI）翻译，还没有母语读者检查过。发现错误请[告诉我们](https://github.com/bervinov/geckon/issues/new/choose)。如有出入，以[英文 README](../../README.md) 为准。*
