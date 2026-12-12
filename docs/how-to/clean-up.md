# Clean up projects and logs

Hangar has four cleaners. The first two only change Hangar's own database. The last two touch files on disk. Old logs always go to the **Recycle Bin / Trash**, so you can restore them; a project folder can also be deleted permanently or moved elsewhere.

## Forget projects whose folder is gone

1. Choose **Hangar → Clean up…** in the menu bar.
2. Under **Missing projects**, click **Forget all missing**. This forgets the missing projects in the list; hidden ones stay in the database.

To forget one: select a project marked *(missing)*, open **Clean** in the detail panel and click **Forget…**, or right-click its row and choose **Forget…** (also in the **Project** menu), and confirm.

Forgetting removes the project and its session history from Hangar. If the folder comes back, or a new session runs there, the project reappears on the next scan.

## Hide noise

Select the project, open **Clean** and click **Hide from Hangar**, or right-click its row and choose **Hide from Hangar**. See [Choose what Hangar scans](configure-sources.md#hide-a-single-project).

## Free space taken by old AI session logs

1. Choose **Hangar → Clean up…** in the menu bar.
2. Under **Old AI session logs**, set the age in days (at least 7) and click **Find**.
3. Check the file count and size, then click **Move … files to the Recycle Bin / Trash**.

This moves Claude Code transcripts (with their subagent and tool-result folders) and Codex rollouts. Hangar keeps the history it already imported, so active time and session counts don't change. Claude Code and Codex can no longer resume those sessions. Each file's age is checked again when you click, so a log written since **Find** (a session still running) stays.

Every project action is also in the **Project** menu and on right-click of a project's row: right-clicking selects the row and shows the same entries in the same order, greyed out where they don't apply. The folder actions there end with **…**: they open **Clean** with the name field ready, and nothing happens until you type the name and click the button.

## Delete a project folder

1. Select the project and open **Clean** in the detail panel (or right-click its row and choose **Move folder to Recycle Bin / Trash…** or **Delete permanently…**).
2. Type the project's name exactly as shown.
3. Click **Move folder to Recycle Bin / Trash**, or **Delete permanently** to skip the Recycle Bin / Trash. A permanent delete can't be undone.

The prompt shows the folder's size from the last scan, so you see how much space it frees. The project stays in Hangar, marked *(missing)*, until you forget it.

## Move a project folder

1. Select the project and open **Clean** in the detail panel (or right-click its row and choose **Move folder…**).
2. Type the project's name exactly as shown.
3. Under **Move into folder**, type the folder it should go into, for example `D:\Archive`. The project folder keeps its name inside it.
4. Click **Move folder**.

The project keeps its sessions, active time, tags, status and notes, and later log lines from the old path land on the new one, as after [a merge](merge-a-moved-project.md). Hangar rescans to read the new folder's size and git state.

Hangar refuses when a folder with that name is already there, when Hangar already has a record at that new path (a project whose folder was removed earlier), or when the target lies inside the project itself. It only moves within one drive or volume; to move to another, move the folder yourself and [merge](merge-a-moved-project.md).

Hangar refuses to delete your home folder or anything above it, a configured scan root (or anything above one), the AI tools' own data folders (`~/.claude`, `~/.codex`, `~/.gemini` and the Hermes Agent folder), `~/.ssh`, `AppData` and `~/Library` (and anything in them), Hangar's own data folder (or anything above it), and `Documents` itself; a project inside `Documents` can still go. The same refusals hold for deleting permanently and for moving. The check runs again at the moment the folder is deleted or moved. Paths are compared after resolving their real spelling, so a root typed in another case still counts.

## Uninstall Hangar (Windows)

Open **Settings → Apps → Installed apps**, find **Hangar** and choose **Uninstall**. It closes Hangar if it runs, and removes the program, its shortcuts, its PATH entry and its start-at-login entry.

It then asks whether to delete your Hangar data (`%APPDATA%\hangar`: projects, tags, notes and settings). The default is **No**, so a later install picks up where you left off. Your projects and AI session logs are never touched.
