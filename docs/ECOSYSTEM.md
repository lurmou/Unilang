# LurmouSuite Local Ecosystem & `mod.translate.v1` Contract

> **Scope:** Cross-application local discovery and capability contract shared by
> `BEEP-Kenshi-Mod-Manager-Plus`, `Unilang`, and any third-party local tools
> implementing the same neutral capability contracts.
>
> **Status:** Draft v1 (2026-12-05)

---

## 1. Local App Discovery Registry

Applications in the ecosystem register a lightweight "app card" JSON file under
a shared per-user directory:

- **Windows:** `%LOCALAPPDATA%\LurmouSuite\apps\<app_id>.json`
- **Linux / macOS:** `$XDG_DATA_HOME/LurmouSuite/apps/<app_id>.json` (fallback `~/.local/share/LurmouSuite/apps/<app_id>.json`)

### 1.1 Atomic Write Rule

Every writer **must** write to `<app_id>.json.tmp` in the same directory and
atomically `rename` it over `<app_id>.json` so readers never observe a truncated
file.

### 1.2 App Card Schema (`schemaVersion: 1`)

```json
{
  "schemaVersion": 1,
  "id": "unilang",
  "name": "Unilang",
  "version": "0.1.0",
  "capabilities": ["mod.translate.v1", "units.translate.v1"],
  "games": ["kenshi", "barotrauma", "minecraft"],
  "runtimeFile": "C:\\Users\\<user>\\AppData\\Roaming\\Unilang\\server.json",
  "headlessLaunch": {
    "exe": "C:\\path\\to\\unilang.exe",
    "args": ["serve", "--idle-exit-min", "15"]
  },
  "uiLaunch": {
    "exe": "C:\\path\\to\\unilang-desktop.exe",
    "urlTemplate": "http://127.0.0.1:{port}/{route}"
  },
  "updatedAt": 1796400000
}
```

Field notes:
- `schemaVersion`: Always `1` for this revision. Unknown fields must be ignored
  by readers for forward compatibility.
- `capabilities`: Neutral, versioned capability IDs (e.g. `mod.translate.v1`).
  Consumers discover providers by capability + `games`, never by hardcoding an
  application ID.
- `runtimeFile`: Points to the provider's live runtime descriptor containing
  `{ "port": 47821, "token": "...", "pid": 12345 }`.
- `headlessLaunch`: Used by host apps (e.g. BEEP Plus) to start the service
  silently in the background without stealing window focus.
- `uiLaunch`: Used when the user explicitly wants to open the provider's UI
  (e.g. engine setup at `#/engines` or manual proofreading).

### 1.3 Readiness & Auth Verification

1. Do **not** treat `runtimeFile` existing as proof that the service is alive
   (a previous crash may leave a stale file).
2. Read `port` and `token` from `runtimeFile` and call `GET http://127.0.0.1:{port}/api/health`.
3. If unreachable and `headlessLaunch` is present, spawn it detached (with
   `CREATE_NO_WINDOW` on Windows) and poll `GET /api/health` (e.g. every 200 ms
   up to 8 s) until HTTP 200 `{ "ok": true, ... }` is returned.
4. All capability requests below carry the header `Authorization: Bearer <token>`
   (or `X-Unilang-Token: <token>`).

---

## 2. Capability Contract: `mod.translate.v1`

A provider advertising `mod.translate.v1` exposes **5 HTTP endpoints** on
`http://127.0.0.1:{port}`:

### 2.1 `POST /api/v1/translate/preview`

Inspects the active load order and reports untranslated entries without writing
any files.

**Request:**
```json
{
  "game": "kenshi",
  "gamePath": "E:\\SteamLibrary\\steamapps\\common\\Kenshi",
  "targetLang": "zh-CN",
  "mods": [
    {
      "id": "Reactive World.mod",
      "name": "Reactive World",
      "path": "E:\\SteamLibrary\\steamapps\\workshop\\content\\233860\\1358096888\\Reactive World.mod",
      "enabled": true
    }
  ]
}
```

- `mods` **must** be ordered in exact game load order (top to bottom). Providers
  use this order to detect strings already covered by later third-party
  translation mods and skip them.

**Response (`200 OK`):**
```json
{
  "game": "kenshi",
  "targetLang": "zh-CN",
  "hasEngine": true,
  "runningGame": false,
  "patchFilename": "Unilang_ZH_Patch.mod",
  "totalMissingUnits": 412,
  "missingChars": 18420,
  "mods": [
    {
      "id": "Reactive World.mod",
      "name": "Reactive World",
      "totalUnits": 520,
      "translatedUnits": 108,
      "missingUnits": 412,
      "missingChars": 18420,
      "skipped": false,
      "reason": null
    }
  ]
}
```

### 2.2 `POST /api/v1/translate/sync`

Starts an asynchronous job that translates missing entries (using TM, termbase,
and optionally MT/LLM) and writes/updates a standalone incremental patch mod.

**Request:**
```json
{
  "game": "kenshi",
  "gamePath": "E:\\SteamLibrary\\steamapps\\common\\Kenshi",
  "targetLang": "zh-CN",
  "mods": [
    {
      "id": "Reactive World.mod",
      "name": "Reactive World",
      "path": "E:\\SteamLibrary\\steamapps\\workshop\\content\\233860\\1358096888\\Reactive World.mod",
      "enabled": true
    }
  ],
  "options": {
    "useMt": true,
    "excludeMods": []
  }
}
```

**Response (`202 Accepted` or `200 OK`):**
```json
{
  "jobId": "job-123",
  "deduplicated": false
}
```

- Providers deduplicate concurrent identical sync requests (returning the active
  `jobId` with `"deduplicated": true`) so double-clicks never enqueue duplicate
  translation jobs.
- If the game is currently running, return `409 Conflict` with a clear error
  message.

### 2.3 `GET /api/v1/jobs/{jobId}` (Snapshot Fallback)

Returns the current state of a job so clients can recover if SSE disconnects or
misses the final event.

**Response (`200 OK`):**
```json
{
  "jobId": "job-123",
  "state": "running",
  "done": 120,
  "total": 412,
  "currentMod": "Reactive World.mod",
  "message": "Translating Reactive World (120/412)",
  "patchFilename": "Unilang_ZH_Patch.mod",
  "patchPath": null,
  "error": null
}
```

`state` values: `"queued" | "running" | "succeeded" | "failed" | "cancelled"`.

### 2.4 `GET /api/v1/jobs/{jobId}/events` (SSE Stream)

Streams structured JSON progress events (`event: progress` / `data: ...`) with
the exact same payload shape as `GET /api/v1/jobs/{jobId}`:

```json
{
  "jobId": "job-123",
  "state": "succeeded",
  "done": 412,
  "total": 412,
  "currentMod": "Reactive World.mod",
  "message": "Generated Unilang_ZH_Patch.mod",
  "patchFilename": "Unilang_ZH_Patch.mod",
  "patchPath": "E:\\SteamLibrary\\steamapps\\common\\Kenshi\\Mods\\Unilang_ZH_Patch\\Unilang_ZH_Patch.mod",
  "error": null
}
```

The stream closes after emitting a terminal state (`succeeded`, `failed`, or
`cancelled`).

### 2.5 `POST /api/v1/jobs/{jobId}/cancel`

Requests safe cancellation of an active job (persisting already-translated
entries to TM/store before exiting).

**Response (`200 OK`):**
```json
{
  "jobId": "job-123",
  "cancelling": true
}
```

---

## 3. Kenshi Patch & Load-Order Guarantees

1. **Zero mutation of source mods:** Original `.mod` files in `Mods/` or Steam
   Workshop are read-only.
2. **Incremental override patch only:** The generated patch is written to a
   fixed path `<gamePath>/Mods/Unilang_ZH_Patch/Unilang_ZH_Patch.mod` containing
   **only** translated string override records (UTF-8 byte-length prefixed),
   never copying unrelated binary records or assets from source mods.
3. **Idempotent load-order placement:** After `succeeded`, the mod manager
   refreshes mod discovery, backs up `mods.cfg` (existing atomic backup logic),
   ensures `Unilang_ZH_Patch.mod` is enabled, and places it at the very end of
   `mods.cfg` (moving it to the end if already present rather than duplicating).

---

## 4. Capability Contract: `units.translate.v1` (Entry Stream Mode & SSOT)

To prevent binary format parsers from bloating Unilang core across dozens of
games, external mod managers or game-specific unpackers can extract abstract
`(key, source)` entries themselves and call Unilang's game-agnostic entry
stream endpoint:

### 4.1 `POST /api/v1/units/translate`

**Request:**
```json
{
  "game": "kenshi",
  "modKey": "Reactive World.mod",
  "modName": "Reactive World",
  "targetLang": "zh-CN",
  "units": [
    { "key": "ITEM:100-rw:name", "source": "Dusty /FACTION/ Blade", "existingTarget": null }
  ],
  "options": { "useMt": true }
}
```

**Behavior (Single Source of Truth):**
1. Upserts the mod & units into Unilang's main SQLite store (`format = "external"`),
   making them immediately visible in Unilang Desktop, Web, and Mobile PWA cloud sync.
2. Resolution order per unit: **Unilang main-store translation (human edits / reviewed / final always win)** → `existingTarget` → exact TM → `Masker` (from `profiles/<game>.toml` + user custom rules) + enabled engine chain.
3. Persists new TM/MT translations back to both the main `translation` table and TM.
4. Returns `{ game, modId, modKey, modName, targetLang, units: [{ key, target, origin, state }], stats }`.

### 4.2 Headless Idle Exit
- `headlessLaunch` starts `unilang serve --idle-exit-min 15`. When there are no
  active jobs and no HTTP requests for 15 consecutive minutes, the headless
  process checkpoints SQLite WAL and exits cleanly. Manually launched desktop
  or server instances do not set `--idle-exit-min` and remain resident.
