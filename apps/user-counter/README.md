# User counter, access requests and release checks

Counts how many devices use each app. Runs on Cloudflare Workers with a D1 database.

One device counts once a day and once a month, however often the app is started, updated or
installed again. The page at `/` shows the numbers after you type the owner password.

## What an app sends

Once a day, `POST /v1/count`:

```json
{ "app": "reefora-drop", "version": "0.16.0", "os": "linux", "code": "<64 hex digits>" }
```

`code` is SHA-256 of `app|YYYY-MM|machine number` (UTC month). It is the same all month, also after a
reinstall, and another one next month, so two months cannot be linked. The machine number itself never
leaves the device. The server stores no address, name or email, and it deletes a month's codes once the
month is over; only the totals stay.

`os` is `linux`, `windows`, `macos`, `android`, `browser` or `other`.

## What it cannot tell

- People: somebody with a phone and a PC counts as two devices.
- Versions from before the counter, devices that are offline, and people who turned it off.
- Fakes: anybody can send made-up codes, so treat a sudden jump with care.

## Full Drive access requests

Google lets only 100 people into a project that it has not verified, so Reefora Drop asks the owner first:

1. The person opens Google Drive > Setup in the app, chooses "Get full access", then "Apply", and sends
   an address and a note. (The other choice there is a Google project of their own, which needs no request.)
2. The request waits on the page at `/`, where the owner accepts or declines it.
3. The app of an accepted person lets them turn on full access. They still sign in at Google.

The server stores the address, the note, the dates and the answer. It never gets a Google token or a file.
The device keeps a secret that belongs to its request; typing the address of an accepted person on
another device gives nothing. Declined requests are deleted after 90 days.

Taking access back stops new sign-ins only. Somebody who is signed in stays signed in.

Accepted people use the Google project that is built into the app. To give them another project, set both
`npx wrangler secret put DRIVE_CLIENT_ID` and `npx wrangler secret put DRIVE_CLIENT_SECRET`.

## Release checks for Reefora Hub

GitHub allows 60 checks an hour per network without a sign-in. `GET /v1/github/repos/<owner>/<repo>/releases`
(also `/releases/latest`) asks GitHub with the owner's token instead and keeps each answer for ten minutes,
so many people cost few requests. Hub falls back to GitHub itself when this gives no answer.

- The token is the secret `GITHUB_TOKEN`. It is never in an answer or in an app.
- Only releases of public repositories of the accounts in `REPO_OWNERS` are given, nothing else.
- Use a fine-grained token with "Public repositories" access and no permissions, so it can do no harm.
- Files are downloaded from GitHub directly.

Set it with `npx wrangler secret put GITHUB_TOKEN`. Without it GitHub refuses most of these requests.
The free plan answers 100,000 requests a day, for all parts of this server together.

## Set up

Needs a free Cloudflare account. In this folder:

1. `npx wrangler login`
2. `npx wrangler d1 create app-counter`, then put the `database_id` it prints into `wrangler.toml`
3. `npx wrangler d1 execute app-counter --remote --file schema.sql` (again after a change to the file)
4. `npx wrangler deploy`
5. `npx wrangler secret put OWNER_KEY`, then type a password of your own

To count another app, add its name to `APPS` in `wrangler.toml` and deploy again.

## Test

`node --test worker.test.mjs`
