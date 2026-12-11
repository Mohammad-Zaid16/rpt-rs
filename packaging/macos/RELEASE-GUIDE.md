# Getting the macOS app: step by step

This builds **rpt-rs Report Exporter.app** (Apple Silicon) on a GitHub-hosted Mac and downloads it. You need a GitHub
account and, for the last part, an Apple Silicon Mac (M1 or newer, macOS 11+). The Mac needs nothing else installed.

## 1. Fork the repository

1. Sign in to GitHub and open <https://github.com/MrSrsen/rpt-rs>.
2. Click **Fork** (top right) → **Create fork**. Your copy appears at `https://github.com/<your-user>/rpt-rs`.
3. In your fork, open the **Actions** tab and click **I understand my workflows, go ahead and enable them**.
   GitHub disables workflows in new forks; without this step nothing will run.

## 2. Push the release branch (Windows PowerShell)

```powershell
cd "<path to your rpt-rs folder>"

# See what has changed (nothing is lost by the steps below; they only add a branch and a commit)
git status
git diff --stat

# Optional safety copy of the whole working folder, without build output
robocopy . ..\rpt-rs-backup /E /XD target dist /NFL /NDL /NJH /NJS

# A release branch. The macOS workflow runs automatically for branches named release/...
git switch -c release/macos-app

# Stage the project source only. Personal files (the *.pdf outputs, demo_database.sql,
# render_report.py, rpt_acc_journal.rpt) stay on this computer and are NOT uploaded.
git add Cargo.toml Cargo.lock README.md apps crates packaging .github/workflows/macos-app.yml
git status          # check the "Changes to be committed" list before continuing
git commit -m "macOS app: GUI, Excel export, PostgreSQL TLS, packaging workflow"

# Connect your fork (replace <your-user> with your GitHub user name) and push the branch
git remote add fork https://github.com/<your-user>/rpt-rs.git
git push -u fork release/macos-app
```

`origin` stays pointed at the upstream repository; nothing is pushed there.

## 3. Run the macOS workflow

The push in step 2 starts it automatically. To start it again later:

1. In your fork, open **Actions** → **macos-app** (left side).
2. Click **Run workflow**, choose the branch `release/macos-app`, click the green **Run workflow** button.

It takes about 15–25 minutes. It builds on an Apple Silicon runner, tests the code, builds the `.app`, then — using the
packaged app only — exports a PDF and an Excel file, checks a database password does not appear in the log, and starts
the GUI. A green tick means every check passed.

The existing **ci** workflow also runs on the push. Its result does not affect the app. (With the newest Rust its
formatting check currently flags `crates/rpt-model/src/enums.rs`, a file this work did not change.)

## 4. Download the app

1. Open the finished **macos-app** run.
2. At the bottom, under **Artifacts**, click **rpt-rs-Report-Exporter-macos-arm64**.
3. Copy the downloaded file to the Mac. Artifacts are kept for 30 days.

## 5. Install and open it on the Mac

1. Double-click the downloaded `rpt-rs-Report-Exporter-macos-arm64.zip`. It contains
   `rpt-rs-Report-Exporter-0.4.0-macos-arm64.zip`; double-click that too. You now have **rpt-rs Report Exporter**.
2. Drag it into **Applications**.
3. Open it. Because it is not signed with an Apple Developer ID, macOS refuses the first time:
   - Click **Done** (or **OK**) on the warning.
   - Open **System Settings → Privacy & Security**, scroll down, click **Open Anyway** next to the app's name, and
     confirm with your password.
   - Alternatively, in Terminal:
     `xattr -dr com.apple.quarantine "/Applications/rpt-rs Report Exporter.app"`
4. If macOS asks to let the app **find devices on your local network**, click **Allow** — otherwise it cannot reach a
   database server on your network.

## 6. Connect to PostgreSQL

In **2. PostgreSQL connection**:

| Field      | Example            |
|------------|--------------------|
| Host       | `192.168.1.20`, `db.example.com` or `localhost` |
| Port       | `5432`             |
| Database   | the database name  |
| Username / Password | your database login |
| Encryption | **Automatic**: off for `localhost`, encrypted and verified for any other host |

Click **Test connection**. You should see *Connected — PostgreSQL <version>*.

If it fails:
- *server does not support TLS*: the server has SSL switched off. Set **Encryption** to **Off** only if the network
  is trusted.
- *certificate*: the server uses its own certificate authority. Click **Choose CA file…** and select its `.pem`, or
  choose **Encrypted, certificate not checked**.
- *password authentication failed*: check the user name and password.
- *timed out / refused*: check the host, port, firewall, and that the server accepts remote connections
  (`listen_addresses` and `pg_hba.conf`).

The password is kept in memory only. It is never saved, shown or logged.

## 7. Generate the PDF and Excel reports

1. **1. Report**: click **Choose .rpt file…** and pick the `.rpt` file.
2. **3. Parameters**: fill them in. Always enter date ranges; blank dates can give an empty report.
3. **4. Output**: choose the folder, tick **PDF** and **Excel**, adjust the file names if you like.
4. Click **Generate**. Progress shows below the button; **Cancel** stops it.
5. When it says *Saved …*, click **Show in folder**.

The PDF and the workbook come from the same run, so they show the same rows, groups and totals. In the workbook, amounts
and dates are real numbers and dates you can edit, sum, sort and filter.

To try it without a database, pick a report that contains saved data (for example
`tests/fixtures/reports/benbrahim777/China Orders, Grouped.rpt` from the repository) and tick
**Use the data saved in the report**.
