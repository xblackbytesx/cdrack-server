# CDRack API v1

The phone's contract (decision 60). The types are `cdrack_core::api`,
shared by the server and `cdrack-client`; this page describes them.

- Base: the address the phone was paired with, then `/api/v1`.
- JSON in and out (`content-type: application/json`), UTF-8.
- `v1` only grows: new calls and new fields, never removed or changed
  ones. Ignore fields you do not know; fields added later are optional.
- Every answer is `cache-control: no-store`.
- Refusals carry `{ "error": "<code>", "message": "<sentence for the
  person>" }`. Codes so far: `bad_request` (400), `unauthorized` (401),
  `not_found` (404), `bad_name` (422), `throttled` (429), `internal`
  (500).

## Authentication

Every call except pairing needs a device token:

```
Authorization: Bearer <token>
```

Cookies are never read on `v1`. A missing, unknown or revoked token, or a
disabled account, answers 401 with `www-authenticate: Bearer`: the phone
should forget the token and offer to pair again. Tokens do not expire;
the person removes devices under Settings, Devices on the web, and an
admin disabling the account or resetting its passphrase removes them all.

## Pairing

1. `POST /api/v1/pairings` with `{ "device_name": "Pixel 10 Pro" }`
   (1 to 64 characters). Answers 201:

   ```json
   { "code": "ABCD-EFGH", "poll": "<secret>", "expires_in_s": 600,
     "interval_s": 3, "approve_path": "/settings/devices?code=ABCD-EFGH" }
   ```

   Show the code (and, if you like, a QR code of the server address plus
   `approve_path`, which only fills the code in). Keep `poll` to yourself.
   At most 10 codes per client address per 15 minutes (429 after).
2. The person signs in on the web, opens Settings, Devices, types the code
   (case, spaces and dashes do not matter), sees the device's name, and
   approves it (optionally under another name) or refuses.
3. `POST /api/v1/pairings/poll` with `{ "poll": "<secret>" }` every
   `interval_s` seconds. Answers 200 with `state`:
   - `waiting`: poll again.
   - `approved`: `token` and `me` are in this answer, the only time the
     token is ever sent. Store it encrypted (Android Keystore).
   - `refused`: the person said no.
   - `expired`: the code ran out (10 minutes), was already collected, or
     never existed. Ask for a new one.

   After `approved` or `refused` the pairing is gone; polling again says
   `expired`.

## Calls

`GET /api/v1/me`: who the token is.

```json
{ "account": { "id": 1, "name": "kim", "display_name": "Kim" },
  "device": { "id": 7, "name": "Pixel 10 Pro" },
  "server_version": "0.4.0" }
```

`POST /api/v1/me/unpair`: the phone removes its own device (signing out).
Answers 204; the token stops working at once.

Catalog sync, streams, downloads and listens follow in phase 4 step 2.
