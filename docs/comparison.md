# Comparison

[geckon](../README.md) · [All pages](README.md)

**Choose something else** if you need Kubernetes, Linux machines or the graphics processor of the Mac in a container. OrbStack [has all three](#what-orbstack-has-and-geckon-does-not). lighter, free and open like geckon, [has the graphics processor and more](#what-lighter-has-and-geckon-does-not).

| | Price at work | Source | A running project sleeps on its own | Engine | Intel images | Window · Kubernetes |
|---|---|---|---|---|---|---|
| **geckon** | free | open | **yes, and wakes on a request** | Docker Engine | QEMU, slow, or FEX, new and off by default | yes · no |
| OrbStack | $96 a year per user | closed | no, only while the Mac itself sleeps | Docker Engine | Rosetta | yes · yes |
| Docker Desktop | free under 250 employees and $10M revenue, then from $15 a month per user | closed | no, the VM stops when no container is running | Docker Engine | Rosetta, but not with Docker VMM | yes · yes |
| lighter | free | open | not found | Docker Engine | Rosetta | no · with kind |
| napbox | free | visible, FSL license | yes, wakes on a request, but starts the services again | its own, no Docker | Rosetta | no · no |
| Kiri | free | open | no, one running container keeps it awake | its own, speaks the Docker API | Rosetta | yes · yes |
| Dory | free | open | no, one running container keeps it awake | Docker Engine | FEX | yes · yes |
| ArcBox | free during the beta | open | no, only uses less memory when idle | Docker Engine | FEX | yes · yes |
| Colima | free | open | no | Docker Engine or containerd | Rosetta, with a flag | no · yes |
| Podman Desktop | free | open | not found | Podman | Rosetta | yes · Kind or Minikube |
| Rancher Desktop | free | open | not found | Docker Engine or containerd | Rosetta, in the settings | yes · yes |
| Apple container | free | open | not found | its own, no Docker API | Rosetta, with a flag | no · experimental |
| dockless | free | open | not found | its own, without a Linux kernel, speaks the Docker API; macOS 26 or later | FEX | not found |

"Not found" means that we looked on the pages of the project and did not see it. If something is wrong or out of date, please open an [issue](https://github.com/bervinov/geckon/issues).

## What OrbStack has and geckon does not

By its [release notes](https://docs.orbstack.dev/release-notes) and documentation, 26 December 2026:

- the graphics processor in containers, with `--device /dev/dri` or `--gpus all`, for Vulkan and OpenGL. This is new in version 2.3, which came out on 24 December 2026;
- Linux machines, with snapshots, and windows of Linux programs next to those of the Mac;
- Kubernetes;
- Rosetta for Intel images;
- files of volumes and images [in Finder](https://docs.orbstack.dev/docker/file-sharing);
- containers can be reached from the Mac by their IP address, without a published port.

Like geckon, OrbStack needs macOS 15 or later, since version 2.3.

**About speed.** While we were making geckon, we compared it with OrbStack 2.2.4, and not with 2.3 yet. So there are no numbers of OrbStack on these pages. On a busy Mac, in our test that only starts programs, geckon was level with OrbStack 2.2.4 (26 December 2026). You can [compare the two](speed.md#compare-it-with-the-docker-you-use-now) on your own Mac.

## What lighter has and geckon does not

[lighter](https://github.com/fieldwork-ai/lighter) is the nearest neighbor: free, open, and like geckon written in Rust on top of Apple's Hypervisor.framework, for Apple silicon and macOS 15 or later. By its pages, 26 December 2026, version 0.13.13, it is stronger here:

- the graphics processor in containers, Vulkan, and Metal for AI models;
- the Neural Engine for ONNX models, and video decoding and encoding in hardware;
- USB sticks in containers;
- Rosetta for Intel images;
- Kubernetes clusters with kind;
- its releases are notarized by Apple.

What we have not found on its pages: single projects that go to sleep and wake on a request, `https://` addresses, and copying from another Docker. It has no window, as it says itself. We have not repeated its measurements, so we do not compare speed with it.

## Where this comes from

From each project's documentation and source code. OrbStack, lighter and dockless: 26 December 2026, all the others: 24 December 2026.

- OrbStack: [price](https://orbstack.dev/pricing), [pause](https://github.com/orbstack/orbstack/issues/1822) and [release notes](https://docs.orbstack.dev/release-notes);
- Docker Desktop: [license](https://docs.docker.com/subscription/desktop-license/), [price](https://www.docker.com/pricing/), [Resource Saver](https://docs.docker.com/desktop/use-desktop/resource-saver/) and [Docker VMM](https://docs.docker.com/desktop/features/vmm/);
- [lighter](https://github.com/fieldwork-ai/lighter) and its [releases](https://github.com/fieldwork-ai/lighter/releases), [dockless](https://github.com/tnayuki/dockless);
- [napbox](https://github.com/coffeecoproject/napbox), [Kiri](https://github.com/libracoder/kiri), [Dory](https://github.com/Augani/dory), [ArcBox](https://github.com/arcboxlabs/arcbox), [Colima](https://github.com/abiosoft/colima/issues/1142);
- [Podman Desktop](https://podman-desktop.io/docs/podman/rosetta), [Rancher Desktop](https://docs.rancherdesktop.io/), [Apple container](https://github.com/apple/container).

## The idea is not new

On servers [Sablier](https://github.com/sablierapp/sablier) and [Lazytainer](https://github.com/vmorganp/Lazytainer) stop or pause idle containers; they run as an extra container and need labels on yours. [sbx](https://github.com/aryanmehrotra/sbx) does it for sandboxes made with its own command. [napbox](https://github.com/coffeecoproject/napbox) runs compose files on a Mac without Docker and starts the services again when they are needed.

What we have not found on the pages of all these programs (24 and 26 December 2026): your usual Docker containers, with your usual compose file, going to sleep with everything they had in memory, giving that memory back to macOS, and carrying on from the same place on the next request.
