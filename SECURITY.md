# Security

## How to report a problem

Please do not open a public issue. Use the **Report a vulnerability** button on the Security tab of this
repository: only the maintainers see such a report. Say what an attacker can do, how to repeat it and which
`geckon version` you have.

Only the latest release gets fixes.

## What geckon protects and what it does not

- geckon works without sudo and with the rights of your user. It installs no system extensions or helpers.
- Containers run in a Linux virtual machine. The folders of your Mac (`/Users`, `/private`, `/Volumes` and the folders
  inside `/opt` and `/usr/local`) are visible in this virtual machine with your own rights, because `docker run -v`
  needs them. A container sees only the folders that you mount into it, but whoever controls the virtual machine can
  read and change all your files.
- The virtual machine can ask your SSH agent to sign, at `/run/host-services/ssh-auth.sock`. A container gets this
  only if you mount the socket into it. It can then use your keys while it runs, but it cannot copy them. Two kinds of
  containers get there without the socket: those with `--privileged`, because they control the virtual machine, and those
  in its network (`--network host`) with seccomp turned off.
- The boundary that protects your Mac is the virtual machine, not the Linux kernel that all containers share. We build
  this kernel ourselves from the source on kernel.org with the settings of Alpine and
  [our changes](guest/modules/README.md). A kernel with fixes comes only with a new version of geckon. In four places it
  guards itself differently from the kernel of Alpine:
  - `init_on_alloc` is off, for speed. This guard makes leaks through kernel bugs harder. Alpine turns it on, the
    default in Linux is off. Programs get only zeroed memory either way.
  - Return addresses lie on a separate stack (`SHADOW_CALL_STACK`) instead of being signed. Both are against the same
    attack, an overwritten return address. Ours is a little weaker: who can already read and write all memory of the
    kernel may find this stack.
  - The guard against a processor that guesses the number of a system call wrong (Spectre v1) cuts this number to the
    size of the table. The usual one makes the processor wait.
  - Memory that a program maps for execution only can be read by the system calls of that same program.
- `~/.geckon/docker.sock` gives full control over the virtual machine. The folder is open to your user only. Do not
  mount the socket into containers that you do not trust, and do not use `--privileged` with them.
- `geckon debug` starts a shell in a container as root, without its limits on memory and processes. Programs of the
  container that you run there get the rights that Docker gives by default and may also look into its other processes, but
  they get no disks and cannot mount anything. In a container with `--pid=host` they may not look into processes: those
  would be all processes of Linux. Simple commands such as `ls` are ours, so a hostile container cannot replace them. Tools
  come from the package mirror of Alpine, and their signatures are checked.
- Published ports (`-p 8080:80`) and ports of containers with `network_mode: host` open on the Mac itself only, on
  127.0.0.1 and ::1. Other computers in your network do not see them. Ports below 1024 are an exception: macOS lets a
  program without sudo open them only on all addresses. geckon closes connections from other computers at once, but they
  can see that the port is open. Port 80 is one of them: it serves the `*.localhost` addresses, `names_port=0` in
  `~/.geckon/config` turns it off. After `geckon https on` port 443 is another one.
- Any program and any user of this Mac can open a `*.localhost` address, with `http` and with `https`, just like a published
  port, and a container is not told who it was. geckon refuses other names, so a page on the internet cannot reach a
  container by pointing its own name at your Mac (DNS rebinding).
- `lan=on` in `~/.geckon/config` opens ports published on all addresses to your local network. It is off by default.
  What to know before you turn it on:
  - Everybody in the same network can then open these ports and wake a sleeping project, in public Wi-Fi and VPN too.
    geckon adds no password and no encryption, so others in this network may also read or change the traffic.
  - geckon accepts only private addresses (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10, link-local and
    unique local IPv6) and the subnets of the Mac itself, so connections from internet addresses are refused.
  - It keeps at most 256 connections from the network at a time and gives them only a limited part of the memory. So
    one device that opens many of them or does not read its answers can neither fill the memory of your Mac nor lock
    out the others: when all places are taken, a device with more than half of them loses its newest one, so that
    another device can get in.
  - A container sees such a visitor under the address of the gateway of its network, the same as a program on your
    Mac: a rule that trusts the gateway now trusts everybody in the network.
  - What does not open to the network: ports published on 127.0.0.1, ports of containers with `network_mode: host`,
    the `*.localhost` addresses, the Docker socket and the SSH agent.
- Programs in containers can connect to programs on your Mac, also to those that listen on `localhost`, by the name
  `host.docker.internal`. A database without a password on your Mac is open to every container.
- **The certificate authority for `https://*.localhost`.** There is none until you run `geckon https on`: neither the installer
  nor `geckon start` adds one, and port 443 is closed. The command makes an authority on your Mac and asks macOS to trust
  it, for websites only and for your user only. macOS asks for your password. If you refuse, the files are deleted and https stays off.
  - What limits it: its certificate says, in a field that programs must not ignore, that it can vouch only for
    `localhost` and names that end in `.localhost`, for no IP address and for no other authority. It ends after two
    years. So a stolen key does not help to pretend to be your bank or GitHub: the certificate check of macOS, curl, OpenSSL and
    Node refused such a certificate when we tried, and `make check` tries it again.
  - What it does not protect from: whoever can read your files can use this key to read or change what goes to your own
    `https://*.localhost` sites. The key is `~/.geckon/https.key`, only your user can read it. Every Mac has a different
    one, and it is not sent anywhere. The keys of the sites themselves are only in memory.
  - An old LibreSSL, such as the one behind `/usr/bin/python3` in macOS, overlooks the limit if a certificate has no list of names
    at all. It does not read the keychain, so it trusts this authority only if you hand it the file yourself.
  - `geckon https off` and `geckon uninstall` delete the key and tell macOS not to trust this very certificate any more.
- With a proxy in the settings of macOS, connections of containers to ports 80 and 443 go through it. A password in `proxy=`
  in `~/.geckon/config` is kept as plain text, only your user can read it. geckon does not read the one that macOS keeps in
  your keychain. Containers use the proxy with this password, but do not see it. If the proxy itself runs in a container of
  geckon, for example with a VPN, Docker and all containers connect without it, and the log says so.
- Docker trusts the certificates that the administrator of this Mac has added, so that `docker pull` works behind a gateway
  that checks https traffic. Whoever has the key of such a certificate can change the images you pull, as well as any site
  you open on this Mac. `certificates=off` in `~/.geckon/config` turns this off. What you have trusted yourself is not passed on.
- `geckon.app` asks only the program `geckon` and the Docker socket on this Mac. If you turn geckon on from the window, macOS
  takes geckon for a part of the app and asks for permissions in its name.
- The app from `geckon.dmg` and the program inside it are signed with the certificate of an Apple developer and run under the
  hardened runtime: macOS does not let other programs put code into them. The program has one entitlement,
  `com.apple.security.hypervisor`, the right to start a virtual machine. The archive that `install.sh` takes has neither.
- A program in Terminal has the permissions of Terminal, and so does geckon. With `geckon autostart on` it is a service of
  macOS with its own ones: macOS asks you before containers can use Documents, Desktop, Downloads, external and network
  disks or connect to other computers in your local network.
- Data in `~/.geckon` is not encrypted by geckon itself. FileVault covers it like the rest of the disk.
- Programs from `linux/amd64` images run through QEMU with the rights of the program it runs, so `sudo`, `su` and `ping`
  work there. QEMU then still obeys its own `QEMU_*` environment variables. So a user inside an `amd64` container who can
  start a setuid program can become root of that container. It gives nothing on your Mac or in the virtual machine. If
  you let untrusted people work inside such a container, start it with `--security-opt no-new-privileges`.
- With `intel=fex` these programs run through FEX, which ignores its own `FEX_*` variables when a setuid program starts.
  Translated code is shared by all containers, so none of them can write it: a program in the virtual machine makes it
  from the contents of the files, without any rights, without network and with a short list of allowed system calls, and
  containers can only read it. A container can keep that program busy or fill the gigabyte that is meant for the
  results: then new programs of other containers start as slowly as the first time. It can also see which parts of a
  library that both have were used by others. File leases (`F_SETLEASE`) are off in the virtual machine with this
  setting, or a container could make others wait for a shared file.

## On a Linux server

[geckon for a server](docs/server.md) is another program, it opens a port to the internet, and other things matter there.
Nobody except us has looked for holes in it yet.

- It works as root: only root can freeze containers and move their memory. The service from this repository may not write to
  the system or look into home folders.
- Its port is 80, unless you change it, and 443 after you have turned `https` on. They are only for the containers that have a
  name in the label `geckon.site`. geckon answers any other name with 404 itself, and over `https` it breaks off the handshake
  and shows no certificate: such a visitor reaches no container, wakes nobody and does not learn which sites are here. If a
  container has several ports, geckon does not guess: one of them may be a debugger.
- The keys of the certificates and of the account at the authority are in `/var/lib/geckon/https`. Only root can read them, and they
  are not sent anywhere. Whoever has the key of a site can pretend to be it until its certificate ends. Every name has a key of its
  own, and every new certificate a new one. geckon cannot revoke a certificate: if a key was stolen, do that with another
  ACME client, delete the files of this name and restart geckon.
- `https` is TLS 1.2 and 1.3 by [rustls](https://github.com/rustls/rustls) with the ciphers of [ring](https://github.com/briansmith/ring),
  the same as in geckon for the Mac. ring has no key exchange that would withstand a quantum computer: whoever records the
  traffic of today could read it, if there is such a computer one day. Of those that ring has, geckon takes the strongest one,
  P-384, as [Mozilla advises](https://blog.mozilla.org/en/mozilla/post-quantum-transition/) for such servers, although browsers
  need one more round trip for it. For secrets that have to last for decades put a web server in front of geckon that has a
  post-quantum one, X25519MLKEM768.
- A connection is for the site that it was opened for. A request to another one gets the answer 421, so a visitor cannot get past
  the certificate of a site with the help of another one.
- Certificates make names public, see [https](docs/server.md#https).
- It refuses requests that two programs could understand differently: with two lengths, with two names, with broken lines. It
  writes `X-Forwarded-For` anew and believes only the one that comes from this server, to `127.0.0.1` or from a container.
  WebSocket is the only other protocol that a connection may change to: after a change to HTTP/2 geckon would not see the next
  requests.
- An answer that nobody has asked for ends the connection, and so does one with two lengths: otherwise one site could answer
  the visitors of another.
- If another web server stands in front of geckon, that one has to tell who the visitor is. Take the headers from the
  [example](docs/server.md#next-to-another-web-server): without them a visitor could write any address there.
- There may be 2,000 connections at once, and a single visitor may take all these places. Another web server in front of geckon
  can set a limit for each address.
- `/run/geckon/docker.sock` can do everything that the socket of Docker can: to use it means to be root. It has the same owner
  and the same rights.
- By itself it connects to nothing except the Docker of this server. After you have turned `https` on, it also connects to the
  authority, Let's Encrypt unless you name another one, and tells it your e-mail address and the names of your sites. Before that it
  opens each new name on port 80, to see whether it leads to this server. The authority proves who it is with a certificate that
  this server trusts.

## What geckon connects to by itself

geckon sends no statistics and no crash reports. By itself it connects only to the package mirror of Alpine Linux: at the first
start for Docker and the other programs in Linux, and later once for each new version of geckon, to see whether there are newer
ones. `update=off` in `~/.geckon/config` turns the second off, `geckon update` does it when you ask. `geckon debug` takes a tool
from the same mirror when you call it for the first time. The mirror sees what any web server sees: your address and which
files you take. The list of packages is signed, and every package is checked against it with the keys of Alpine Linux that
come with geckon. geckon does not look for new versions of itself.

`geckon use`, or **Set up docker** in the window, connects to download.docker.com and github.com, only when you ask for it and
only if this Mac has no `docker` command, Compose or buildx of its own. It takes four files of Docker there, the addresses and
their SHA-256 are in `src/client.txt`, and refuses a file with any other sum.

## How to check a release

`geckon.dmg` is made on the Mac of the developer, because the key of the signature is there and does not go to GitHub. Apple
looks through every image before it agrees to attach its answer (notarization). macOS checks both when you open the app. To see
it yourself:

```
codesign --verify --deep --strict --verbose=2 /Applications/geckon.app
spctl --assess --verbose=2 /Applications/geckon.app
```

The second line must end with `source=Notarized Developer ID`. This tells who has signed the app and that nobody has changed it
since, but not which commit it was built from.

For the archive it is the other way round. It has no signature of an Apple developer, but GitHub builds it and signs where and
from which commit. Every archive has a `.sha256` file next to it, and `install.sh` compares them. The installer does not keep
the archive, so to check it, download it once more. You need [gh](https://cli.github.com), signed in to GitHub:

```
gh release download v0.3.0 --repo bervinov/geckon --pattern '*-macos-arm64.tar.gz'
gh attestation verify geckon-0.3.0-macos-arm64.tar.gz --repo bervinov/geckon
```

The kernel inside is built apart and has a release of its own, `kernel-7.3.11-3`. GitHub signs its files in the same way.
The build of geckon takes only files with the sums from `guest/modules/kernel.sha256`.

Eight small programs of our own for Linux lie in the repository already built, so that `make` works without Docker. GitHub
builds them again from the sources next to them at every change and compares every byte: the job `programs` in
`.github/workflows/ci.yml`. To do the same yourself: `sh guest/modules/build.sh programs && git diff --exit-code guest`.
