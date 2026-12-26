<div align="center">

<img src="assets/logo.png" alt="LRGEX Logo" width="220">

# LRGEX Restore
Your Windows folders. Remembered.

**Version 1.8.0**

**Automatic folder backup, versioning, and restore after a Windows reinstall.**

**Windows Installer & Portable • Open Source • GPL-3.0 Licensed**




</div>

<table align="center">
<tr>
<td align="center">
<img width="1377" height="774" alt="Recording 2026-08-04 064951 (2)" src="https://github.com/user-attachments/assets/c12d3e0b-6166-4692-adb4-5af26ed3025c" />
</td>
</tr>
</table>

---

## Ever formatted your PC?

You know the feeling.

Windows is fresh. Your apps are reinstalled. Then you launch your favorite game...

**Your saves are gone. Your important folders are gone.**

Your application settings? **Gone.**

Hours of progress and years of customization disappear because Windows doesn't protect those folders.

**LRGEX Restore remembers them, keeps them synchronized, and restores them to their exact original locations after you reinstall Windows.**

---

## A format takes two things from you

**Your files. And where they belonged.**

Game saves and app settings live deep inside your Windows drive, in folders you never chose and won't remember. A copy alone doesn't save you if you don't know where to put it back.

**LRGEX Restore remembers both: what you had, and exactly where it was.**

| | |
|---|---|
| 🎮 **Game saves** | Continue where you stopped |
| ⚙️ **App settings folders** | Back where your programs expect them |
| 🤖 **AI agent folders** | Skills, memory and chats of tools like Claude Code and Antigravity |
| 📁 **Any folder you'd miss** | Back in its original place |

**Format Windows. Keep what's yours.**

*Made for the folders that matter, not for full-disk backups.*

---

## How it works

1. **Choose a folder** — game saves, app settings, projects, or anything important.
2. **LRGEX Restore backs it up automatically** — changes are compressed and stored in your backup folder on your sync schedule.
3. **Reinstall Windows** — without worrying about lost files.
4. **Restore with one click** — every folder returns to its original location automatically.

**Set it once. Forget about it. Your files are there when you need them.**

---

## Why LRGEX Restore?

- **One-click protection** — right-click any folder and choose **"Add to LRGEX Restore"**.
- **Works with any cloud** — OneDrive, Google Drive, Dropbox, Mega, iCloud, NAS, Syncthing, or even a local drive.
- **Automatic synchronization** — changes are backed up in the background.
- **Built-in version history** — restore previous snapshots whenever you need them.
- **Automatic restore** — after reinstalling Windows, missing folders are restored to their original paths.
- **Installer or portable** — use the Windows installer (`LRGEXRestore-Setup.exe`) for shortcuts and `lr` in PATH, or the standalone portable `LRGEXRestore.exe` with no dependencies.

---

## Features

- **Automatic backup** — new and changed files back up to your cloud automatically
- **Snapshot versioning** — changes are captured as a snapshot on each sync run. Roll back any folder to a previous snapshot (depth set by Max Versions)
- **Auto-restore** — after a format, missing folders are restored automatically
- **Drive-letter healing** — if your data drives get different letters after a format, paths are fixed automatically and backups follow. Folders on the Windows drive always stay on the Windows drive
- **Right-click integration** — right-click any folder in Explorer to protect it
- **Configurable sync interval** — 1 minute or more, your choice
- **Exclusions** — skip app-locked subfolders that cause false errors
- **Export/Import** — move your folder list to a new PC
- **Health lamp** — live status: green (safe), amber (syncing or retrying), red (needs attention); after you protect, toggle, or stop protecting a folder, the bar confirms the result right away before returning to normal status
- **Windows notifications** — background backups tell you once if a folder has a real problem across multiple days, and clicking the notification opens LRGEX Restore
- **Auto-update** — the app checks for new versions and updates itself
- **Command line** — do the same from a terminal or a script with `lr`

### What happens when you delete files?

- **Delete one file**: it leaves the backup. The old version lives in versioning. Does NOT come back on restore.
- **Delete the entire folder**: if auto-restore is ON, auto-restore brings it all back.

### The Tools menu, explained

Every item in **Tools**, what it does, and when to use it:

| Tool | What it does | When to use it |
|---|---|---|
| **Junction Health Check** | Lists every protected folder with its backup size, last-backup age, and source status — a full checkup of your protection | Anytime you want to verify everything is healthy |
| **Find Game Saves…** | Searches your PC for game saves (Saved Games, Documents, AppData, ProgramData and the folders of your Steam, Epic, GOG and Ubisoft games) and offers to protect what it finds, with the size of each folder. It knows the save places of more than 11,000 games and also recognizes games it does not know. "Maybe a game" is not selected, so you decide. Saves already inside a cloud drive or beside your backup folder on another drive are shown at the bottom and left unticked by default. Saves that a store keeps itself (Steam Cloud, Ubisoft, GOG Galaxy, Game Pass) are skipped | After installing the app — find your game saves in one click instead of hunting for them manually |
| **Repair Missing Folders…** | If a protected folder's drive was replaced, reformatted, or its path can't be found, this lets you pick the folder's new location — the backup follows automatically | After a format where a drive letter changed in a way auto-healing couldn't resolve, or after swapping a dead drive |
| **Set Sync Interval…** | How often the scheduled backup runs — from 1 minute to 31 days (default: 24 hours) | If you want more or less frequent backups |
| **Set Max Versions…** | How many historical snapshots to keep per folder (default: 2) | If you want deeper history to roll back to |
| **Manage Exclusions…** | Folders/files by name that are skipped during backup (e.g. cache dirs, lock files that cause false errors) | If the sync log shows "[SKIP] locked/unreadable" for files you don't care about |
| **View Sync Log** | The full technical log of every sync cycle: what was backed up, what was skipped and why, heal/migration events | When diagnosing behavior or checking what happened in the last sync |
| **Export Configuration** | Saves your folder list and settings to a file | Before a format (belt-and-suspenders alongside your cloud copy) or to clone your setup to another PC |
| **Import Configuration** | Loads a previously exported configuration | On a new PC, to restore your folder list in one step |
| **Right-Click Sync** (toggle) | Enables/disables the "Add to LRGEX Restore" entry in Windows Explorer's right-click menu — ON by default | If you don't want the context-menu entry, or want it back after disabling |
| **Unlink from Windows…** | Removes the scheduled task, right-click menu, and registry entries — full clean uninstall of Windows integration | When you want to stop using the app or reset its Windows hooks |

### The `lr` command

Open a new terminal (CMD or PowerShell) and type `lr`. It shows every command with a short explanation.

```text
lr status                          Show backup health
lr add "C:\Games\MyGame\Saves"     Protect a folder and back it up now
lr sync                            Back up everything that changed
lr restore "Saves"                 Restore the latest backup
```

Always put paths in quotes. Scripts can add `--json` for clean output and `--yes` to skip questions.

---

## Installation

1. Download and run **`LRGEXRestore-Setup.exe`** (Windows installer — adds Desktop/Start Menu shortcuts and `lr` to PATH), or download the standalone portable **`LRGEXRestore.exe`**
2. Run it — pick a **backup folder** inside your cloud service (OneDrive, Google Drive, etc.) so your files survive a format. A local folder works too, but won't survive a format.
3. The app opens from your backup folder automatically (or launch it anytime from your Desktop or Start Menu shortcut)
4. Right-click any folder you want to protect — select **"Add to LRGEX Restore"** (menu is enabled automatically; toggle via Tools → Right-Click Sync)

Your folders are now backed up automatically on your sync schedule.

---

## Restore after a format

> **Before you format:** wait until your cloud drive has finished uploading your backup folder. Backups are not encrypted, so anyone with access to your cloud folder can read them.

1. Reinstall your cloud service and let it download
2. Open `LRGEXRestore.exe` from your home folder
3. Click **"Restore Now"** — or enable auto-restore per folder to make it automatic

Every folder goes back to its exact original path. Best is to restore first and then install your programs — if they are already installed that is fine too, your new files stay.

## Moving to a new PC

> Use one backup folder per PC — two PCs in the same backup folder overwrite each other.

1. Install **LRGEX Restore** on the new PC and let your cloud backup folder finish downloading
2. Run LRGEX Restore and pick that same backup folder — first setup recognizes an existing backup folder and connects it automatically without creating a new subfolder
3. Press **"Restore Now"**

Best is to restore first and then install your programs — if they are already installed that is fine too, your new files stay. The files come from your backup, not from the old disk:

- **Folders on the Windows drive** always restore to the Windows drive of the new PC — even if you plugged your old Windows disk in under another drive letter, and even if your Windows user name changed.
- **Folders on a data disk** follow that disk to its new drive letter automatically when the disk is in the new PC. If the disk is not in the PC (or was replaced), use **Tools → Repair Missing Folders…** to pick the new location.

> **Tip:** Update to **v1.8.0** before moving to a new PC. Earlier versions (up to v1.7.5) could follow a Windows-drive folder onto the old Windows disk when it was plugged in.
>
> **If a folder already shows the letter of the old disk:**
> - **To keep your old backup and version history:** unplug the old disk, create the target folder on the Windows drive if needed, and use **Tools → Repair Missing Folders…** (or run `lr repair "<old path>" "<new path>"`). Press **Restore Now** only if you want the backed-up files back on top of this PC's folder (new files on this PC stay in normal folders, and any replaced files are saved in **Versions** under **Saved for you**; game folders are replaced completely after saving this PC's save in **Versions**).
> - **If your newer files are already on the Windows drive:** click **Stop Protecting**, answer **No** to deleting the backup, and protect the folder on the Windows drive again (this starts a fresh backup there).

---

## Requirements

- Windows 10/11
- A cloud service recommended (survives a format). Local folder works but won't survive a format.

## Windows Defender false positive

Windows Defender may flag LRGEX Restore as a false positive (`Trojan:Win32/Bearfoos.B!ml` / `Behavior:Win32/Persistence.A!ml`). The exe has been [scanned on VirusTotal](https://www.virustotal.com/gui/file-analysis/Y2U4ZjhhYmM3ZDc0NDRkNzk5MDZhMjdhYjAxYzNjNzk6MTc4NjczMTY3Ng==) with no detections at the time of scanning. Defender's machine learning flags the app because it:

- Copies itself to your chosen home folder (self-copy)
- Creates a scheduled task for automatic syncing (persistence)
- Registers a right-click context menu (registry persistence)
- Adds its folder to your PATH, so the `lr` command works

These are the app's core features, not malware behavior. The source code is fully open under GPL-3.0.

**To fix:** add the home folder to Defender exclusions:

1. **Settings → Privacy & Security → Windows Security → Virus & threat protection**
2. **Manage settings → Add or remove exclusions → Add an exclusion → Folder**
3. Select your LRGEX Restore home folder

---

## License

GNU General Public License v3. See [LICENSE](LICENSE) and [TRADEMARK.md](TRADEMARK.md).

### The list of games

Find Game Saves uses the [Ludusavi Manifest](https://github.com/mtkennerly/ludusavi-manifest) (MIT license). Its data comes from [PCGamingWiki](https://www.pcgamingwiki.com), license [CC BY-NC-SA 3.0](https://creativecommons.org/licenses/by-nc-sa/3.0/), and from Steam. The app contains an unchanged, compressed copy (`assets/games-list.zst`), which stays under that license and not under the GPL.

The app downloads a public list of games from GitHub, at most once a day. It sends nothing about you or your files.
