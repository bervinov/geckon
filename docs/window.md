# The window and the icon in the menu bar

[geckon](../README.md) · [All pages](README.md)

`geckon.app` shows who is running, who is asleep and how much memory went back to the Mac. You do not have to use it: everything works from Terminal too, and geckon does the same work whether the window is open or not.

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/window.dark.png">
  <img alt="The window of geckon. On the left the list of projects, and below it the switch, the memory in use and the memory that went back to the Mac. On the right the project shop: its addresses, four containers and their log." src="img/window.light.png" width="800">
</picture></p>

*The projects and numbers in these pictures are made up.*

## What is in the window

**On the left**

- Your projects and containers. The sign next to each one tells its state: a yellow light is on while it is running, a moon means that it is asleep, and an empty circle that it is stopped.
- Below them is the switch. It turns geckon on and off, like `geckon start` and `geckon stop`.
- Under the switch is the memory geckon has in use, and the memory of sleeping projects that went back to the Mac.
- **Sleep after** is the setting [`sleep_after`](settings.md#settings): how long a project waits for a request before it falls asleep.
- **Start at login** is [`geckon autostart`](install.md#after-you-restart-the-mac).

**On the right,** the project you have chosen

- When it falls asleep, or [why it stays awake](sleep.md#when-a-project-falls-asleep).
- Its [addresses](addresses.md). A click opens the site.
- Its containers: processor, memory and ports. A click on the port of a site opens it, a click on another port, such as that of a database, copies `localhost:5432`.
- The log of all its containers in one list, with a search. Reading the log does not wake a sleeping project.

**Sleep**, **Wake up**, **Stop** and **Start** work on the whole project, the small button at the end of a line on one container.

An open window asks geckon for memory and processor every two seconds, and no sleeping project wakes up from that. While the window is closed, the app asks only when Docker says that something has changed.

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/asleep.dark.png">
  <img alt="A sleeping project in the window: asleep for 3 hours, the first request wakes it up, 1.2 GB went back to the Mac." src="img/asleep.light.png" width="600">
</picture></p>

## The icon

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/icon.dark.png">
  <img alt="Three states of the icon: a pale gecko, a gecko with its eyes open, a gecko with its eyes closed and the number 2." src="img/icon.light.png" width="300">
</picture></p>

geckon is off · geckon is on · two projects are asleep

The red button closes only the window. The app stays in the Dock and in the menu bar, and a click on its icon in the Dock opens the window again. The menu of the other icon lists the projects with their addresses and the same buttons. **Quit the app** removes both icons, and geckon keeps running.

## The first launch

The installer puts the app into the `Applications` folder inside your home folder, but does not open it. Open it there, in Spotlight or with this command:

```sh
open ~/Applications/geckon.app
```

**geckon has no signature of an Apple developer yet.** macOS checks the signature of programs that a browser has downloaded, so an app from the installer opens right away. If you downloaded the archive in a browser yourself, macOS says that it cannot check the app for malicious software. Then:

1. Click **Done**, not **Move to Trash**.
2. Open **System Settings** > **Privacy & Security**, scroll down and click **Open Anyway**.
3. When the question appears again, click **Open**. After that macOS does not ask any more.

Do this only with an archive from this repository. How to check that GitHub built it from this code: [SECURITY.md](../SECURITY.md).

After an update quit the app and open it again: the installer does not close the old window. If it says that the previous version is still running, turn geckon off and on again.

If you installed geckon with Homebrew, the app is in the folder of the formula: `brew info geckon` says how to open it.

**The icon after login.** **Start at login** starts geckon itself, not the icon. To see the icon too, add `geckon.app` in **System Settings** > **General** > **Login Items**. Then it is only in the menu bar until you open the window.

## What the window does not have

Images, volumes and networks, and a way to create a container: for them there is the `docker` command. [`geckon use`](install.md), [`geckon import`](moving.md) and most of the [settings](settings.md#settings) are in Terminal too.
