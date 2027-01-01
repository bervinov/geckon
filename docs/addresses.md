# Addresses, ports and your phone

[geckon](../README.md) · [All pages](README.md)

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/addresses.dark.svg">
  <img alt="On this Mac you open http://shop.localhost or localhost:3000. A phone in the same network gets in only with lan=on, by the address of the Mac. Connections from the internet are refused." src="img/addresses.light.svg" width="600">
</picture></p>

## Addresses without ports

Web containers also get an address, no `-p` needed:

| Address | What opens |
|---|---|
| `http://shop.localhost` | the project `shop` |
| `http://web.shop.localhost` | its service `web` |
| `http://blog.localhost` | a container called `blog` |

`geckon status` lists them all. geckon takes the port from `ports`, `expose` or the image. If there is none, if it chose the wrong one, or if the container is on the host network, set the label `geckon.port: "3000"`. An underscore becomes a dash: the project `my_app` is at `http://my-app.localhost`. If a service runs in several copies, the address opens the first one. Vite, Django and Rails accept such names in development without any settings.

It is plain HTTP on port 80, until you turn on [https](#https). Safari understands such names from macOS 26 on. If something else already uses port 80, geckon leaves it alone, says so in `geckon status` and takes the port when it is free. Another port for these addresses is `names_port` in the [settings](settings.md#settings).

These addresses are for this Mac only. They do not open from other containers: there, use the name of the service, as in any Docker. If the macOS firewall is on, it may ask whether geckon can accept incoming connections. For these addresses you can refuse.

## https

If your site needs https while you work on it, the same addresses can have it: `https://shop.localhost`. Often http is enough: `http://*.localhost` [counts as a secure address](https://developer.mozilla.org/en-US/docs/Web/Security/Secure_Contexts), so service workers and `crypto` work there too. You need https, for example, if another site sends people back only to `https://` after they sign in (OAuth).

**What will happen.** Browsers believe an https address when somebody they trust vouches for it. No public authority vouches for `*.localhost`, so geckon makes a small authority of its own, on your Mac and only for it. macOS has to trust it, so **macOS will ask for your password**. The password goes to macOS, not to geckon. If you refuse, https stays off. Until you run the command below, there is no such authority, and port 443 is closed.

This authority can vouch only for `localhost` and names that end in `.localhost`, and macOS leads them all to this same Mac. The limit is written into its certificate. So even if a program on your Mac steals its key, it cannot use it to pretend to be your bank or GitHub. It could only read what goes to your own `https://*.localhost` sites. macOS trusts it for websites only and for your user only. More about this is in [SECURITY.md](../SECURITY.md).

```sh
geckon https on
```

`geckon status` then shows the addresses with `https://`. Those with `http://` go on working.

- **The container** gets ordinary HTTP, as before, and the header `X-Forwarded-Proto: https`, as behind any other proxy.
- **Programs with their own list of certificates,** such as Node, Python and Java, do not know this authority. Show them the file `~/.geckon/https.crt`. For Node: `NODE_EXTRA_CA_CERTS=~/.geckon/https.crt`.
- **The port** is 443, another one is `https_port` in the [settings](settings.md#settings). If a container has opened it itself with `-p 443:443`, the container keeps it, `http://` addresses stay, and `geckon status` tells you.
- **HTTP/2** does not work at these addresses, browsers use HTTP/1.1.
- **The term** is two years. In the last month `geckon status` reminds you to run `geckon https on` again.
- **To turn it off:** `geckon https off`. It deletes the key and tells macOS not to trust the certificate any more, so macOS asks for the password once more. `geckon uninstall` does the same.

So far we have tried this with the certificate check of macOS, `curl`, OpenSSL and Node, not yet in Safari, Chrome and Firefox.

## Ports

Published ports, TCP and UDP, open on this Mac as usual: `-p 3000:3000` is `localhost:3000`.

- Ports are reachable from this Mac only, until you turn on [`lan`](#from-your-phone). TCP ports below 1024, like 80 for the `*.localhost` addresses, look open from outside, because macOS lets a program without sudo open them only on all addresses, but geckon closes such connections at once.
- UDP ports below 1024 open only with `lan=on`.
- A container with `network_mode: host` gets its TCP ports on the Mac, but not the UDP ones.
- A port published on another address, such as `-p 127.0.0.2:3000:3000`, does not answer. Write `127.0.0.1` or no address at all.
- The Mac cannot reach a container at its own address, such as `172.17.0.2`, only through a port or at [`NAME.localhost`](#addresses-without-ports).
- If a port is already taken on the Mac, `docker run -p` does not complain, but `geckon status` says so.

A container reaches a program on your Mac at `host.docker.internal`. The names other Dockers use for the Mac, like `host.orb.internal`, work too.

## From your phone

Ports open on this Mac only. To see your site on a phone or on another computer in the same network, write `lan=on` into the [settings](settings.md#settings). `geckon status` then shows the address to type there:

```
lan     http://192.168.1.23:3000 web
```

This opens **every** port published on all addresses, like `-p 3000:3000`, databases without a password too, and in any network you join, also in a café. Keep such a port to yourself with `-p 127.0.0.1:5432:5432`. Everything else stays on the Mac: `*.localhost` addresses, ports of containers with `network_mode: host`, the Docker socket.

Connections from internet addresses are refused, for example when your router forwards a port to the Mac. geckon does not encrypt the connections and keeps at most 256 of them from the network at a time. When all are taken, a device that holds more than half of them loses its newest one, so that another device can get in.

If the macOS firewall is on, it asks whether geckon can accept incoming connections: this time allow it. If you refused before, change that in System Settings > Network > Firewall > Options.

So far we have only tried this from the same Mac, by its address in the network, not from a real phone.
