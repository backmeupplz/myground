<p align="center">
  <img src="website/logo.svg" width="128" alt="MyGround logo" />
</p>

<h3 align="center">MyGround</h3>
<p align="center">Self-hosting platform — hold your ground</p>

<p align="center">
  <a href="https://github.com/backmeupplz/myground/releases/latest"><img src="https://img.shields.io/github/v/release/backmeupplz/myground?style=flat-square&color=7d82d9" alt="Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-7d82d9?style=flat-square" alt="License" /></a>
</p>

<p align="center">
  <img src="website/screenshot-dashboard.png" width="720" alt="MyGround dashboard" />
</p>

---

MyGround is an open-source alternative to Umbrel and CasaOS: it lets you self-host apps like Immich, Nextcloud and Jellyfin at home with a single command, and backs each of them up off-site with encrypted restic backups. It is one binary for the Linux or macOS machine you already have, and it handles Docker orchestration, Tailscale/Headscale/Cloudflare networking and GPU passthrough so you don't have to.

## Apps

| App | Replaces | Highlights |
|-----|----------|------------|
| **Immich** | Google Photos | Photo/video management, ML, GPU support, DB backup |
| **Nextcloud** | Google Drive/Calendar | File sync, contacts, calendar, DB backup |
| **Anytype** | Notion, Obsidian Sync | Self-hosted local-first sync network |
| **Paperless-ngx** | Google Drive search, manual filing | Document OCR, watched inbox, PostgreSQL backup |
| **Jellyfin** | Netflix/Plex | Media streaming, GPU transcoding |
| **Navidrome** | Spotify (library) | Music server, Subsonic-compatible |
| **Vaultwarden** | Bitwarden | Password manager |
| **Plaintext** | 1Password, Bitwarden | End-to-end encrypted password manager, shared vaults |
| **Pi-hole** | — | Network-wide ad blocking & DNS |
| **Beszel** | — | Server monitoring & alerts |
| **qBittorrent** | — | Torrent client with web UI |
| **Memos** | Google Keep | Lightweight note-taking |
| **Karakeep** | Pocket, Raindrop.io | Bookmark and read-it-later archive with full-text search |
| **File Browser** | — | Web-based file manager |
| **Audiobookshelf** | Audible | Audiobooks & podcasts, progress sync |
| **MeTube** | YouTube downloaders | yt-dlp web UI |
| **Kavita** | Calibre-web, Komga | Manga, comics, ebooks, OPDS |
| **Open WebUI** | ChatGPT UI | LLM web interface, works with Ollama |
| **Ollama** | — | Local LLM runner, GPU support |
| **Voicebox** | ElevenLabs, WisprFlow | Local-first voice cloning, TTS, and transcription |
| **Gitea** | GitHub, GitLab | Self-hosted Git, issues, PRs |
| **Kaneo** | Jira, Linear | Project management, issues, PostgreSQL backup |
| **Agentboard** | Jira, Linear (for AI agents) | Realtime kanban for agents, API keys, markdown, file attachments |
| **Firefly III** | Mint, YNAB | Personal finance, budgets, DB backup |
| **Home Assistant** | SmartThings | Home automation, smart device control |
| **Vane** | Perplexity | AI-powered search, local LLM support |
| **Mealie** | Paprika, Tandoor | Recipes, meal planning, shopping lists |
| **Groceries** | AnyList, Bring! | Tiny shared shopping lists, live sync, autocomplete |
| **Stirling PDF** | Adobe Acrobat online tools | Browser PDF toolbox, OCR, signing, automation |

## Features

- **One-command app install** — deploy any app with `myground app install <name>`
- **Encrypted backups** — scheduled Restic backups with restore, including database dump/restore
- **Tailscale, Headscale & Cloudflare** — choose hosted Tailscale or a self-hosted Headscale control plane with MagicDNS, plus optional Cloudflare routes
- **GPU passthrough** — automatic GPU detection for Immich ML, Jellyfin transcoding, and Ollama
- **Web dashboard** — manage apps, backups, and settings from your browser
- **CLI + REST API** — full control from terminal or scripts ([API docs](https://myground.online/docs.html))
- **Auto-updates** — keep apps up to date automatically; replaced Docker images are deleted

## Install

```bash
curl -fsSL https://myground.online/install.sh | sh
```

Or via package manager:

```bash
# Homebrew
brew install backmeupplz/tap/myground

# Arch (AUR)
yay -S myground-bin

# Debian/Ubuntu (.deb)
# See https://myground.online/docs.html
```

## How it compares

Umbrel, CasaOS, Cosmos, YunoHost and Runtipi also install apps in Docker and manage them from a web dashboard. MyGround differs in three ways. Most apps support scheduled restic backups to S3-compatible storage (AWS S3, Backblaze B2, Wasabi, Cloudflare R2, MinIO) or a local disk once you turn backups on in the setup wizard, when installing an app or under Manage -> Backups, with database dumps, snapshot browsing and one-click restore. Each app can get its own Tailscale address with automatic HTTPS, so you reach it from anywhere without opening ports, or go public through a Cloudflare Tunnel. And MyGround is a single MIT-licensed binary on the Linux or macOS machine you already use rather than an operating system that takes over the disk, with everything the dashboard does also available in the CLI and the REST API.

The alternatives are the better pick in other cases. Umbrel is a polished appliance with more than 300 apps and its own hardware, although its license is noncommercial. YunoHost has the largest catalog and can run your own email server. CasaOS and Runtipi are simple dashboards for a Linux box you already run, and Cosmos puts a security layer in front of all your containers. TrueNAS is a full NAS operating system built around ZFS, so it suits a machine whose main job is storage. MyGround's catalog is smaller and curated, and its community is much smaller than any of these.

The [full comparison](https://myground.online/compare) has a feature table and sources for every claim.

## FAQ

### What's the easiest way to self-host Immich and Nextcloud at home with backups?

Run the install command above on a Linux or macOS machine, then install the apps from the dashboard or with `myground app install immich` and `myground app install nextcloud`. Add a backup destination, such as an S3 or Backblaze B2 bucket or a local disk, and turn backups on in the setup wizard, when installing an app or under Manage -> Backups. Each app is then backed up on your schedule, including a dump of its database, and can be restored with one click. Immich's machine learning can use an NVIDIA or Intel GPU. To reach your photos and files away from home, turn on Tailscale and each app gets its own HTTPS address on your tailnet.

### What are good alternatives to Umbrel or CasaOS?

MyGround is one, and the [comparison](https://myground.online/compare) covers it alongside Cosmos, YunoHost and Runtipi. Choose MyGround if you want off-site backups, per-app Tailscale HTTPS and an API your scripts and AI agents can drive on a machine you already use. Choose YunoHost for the largest catalog or your own email server, Cosmos for a security layer in front of your containers, and TrueNAS if the machine is mainly a NAS.

## Releasing

Publish a release on [git.borodutch.com](https://git.borodutch.com/backmeupplz/myground):

```bash
tea release create --repo backmeupplz/myground --tag vX.Y.Z --title vX.Y.Z
```

Forgejo Actions (`.forgejo/workflows/release.yml`) builds the four binaries and the `.deb` files, publishes the GitHub Release with the same assets (installers, Homebrew and the APT repo download from GitHub), attaches them to the Forgejo release and updates the Homebrew tap. `aur.yml` pushes the AUR package. GitHub Pages rebuilds the APT repo when the GitHub Release is published.

## Links

[**Docs**](https://myground.online/docs.html) · [**Compared with Umbrel, CasaOS and others**](https://myground.online/compare) · [**Discord**](https://discord.gg/7fNjZEFrh6) · [**License**](LICENSE)
