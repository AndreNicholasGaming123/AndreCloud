# AndreCloud

AndreCloud is a self-hosted file hosting starter project. The static frontend is deployable to GitHub Pages; the Rust API and file storage run on a separate server.

## Architecture

- `frontend/`: static HTML/CSS/JavaScript website for GitHub Pages.
- `backend/`: Rust + Axum API, SQLite metadata database, and files stored on local disk.
- Share links are public, unguessable URLs handled by the backend (`/s/<token>`).
- Admin operations require a bearer token.

**Important:** GitHub Pages does not run Rust, store user uploads, or provide a 1 TB storage bucket. You must deploy the backend to a server with persistent disk storage. To reach 1 TB, provision at least 1 TB of durable storage and backups. A server's disk size, bandwidth, provider upload limits, and costs determine the real capacity.

## 1. Deploy the frontend to GitHub Pages

1. Create a GitHub repository named `AndreCloud`.
2. Upload this project's contents to the repository root.
3. In GitHub, open **Settings → Pages**.
4. Set the source to **GitHub Actions**.
5. Push to the `main` branch. The workflow in `.github/workflows/pages.yml` publishes `frontend/`.
6. Open the Pages URL shown in the Actions deployment.

The frontend does not contain an API secret. Enter the backend URL and admin token into the website when using it. The token is held in the current browser tab only.

## 2. Run the Rust backend

Requirements: Rust stable toolchain and a persistent writable disk.

```bash
cd backend
cp .env.example .env
```

Edit `.env` and set `ADMIN_TOKEN` to a long random secret. Set `PUBLIC_BASE_URL` to the public HTTPS URL of your backend. For production, set `CORS_ALLOW_ORIGIN` to your exact GitHub Pages origin, such as `https://YOUR-USERNAME.github.io` (or the custom domain origin).

Run:

```bash
set -a
. ./.env
set +a
cargo run --release
```

The API listens on port 8080 by default. Put it behind HTTPS using a reverse proxy or hosting platform. Keep `STORAGE_DIR` on a persistent volume; do not use an ephemeral container filesystem.

## 3. Docker

Build and run from the `backend/` directory:

```bash
docker build -t andrecloud-api .
docker run -d --name andrecloud \
  -p 8080:8080 \
  -v andrecloud-data:/data \
  -e ADMIN_TOKEN='replace-with-a-long-random-secret' \
  -e STORAGE_DIR=/data/files \
  -e DATABASE_URL=sqlite:///data/andrecloud.db \
  -e PUBLIC_BASE_URL='https://your-api.example.com' \
  -e CORS_ALLOW_ORIGIN='https://YOUR-USERNAME.github.io' \
  andrecloud-api
```

Ensure `/data` has enough persistent disk space. Configure backups for both the database and uploaded files.

## API

All `/api/*` endpoints require `Authorization: Bearer YOUR_ADMIN_TOKEN`.

| Method | Path | Purpose |
|---|---|---|
| GET | `/health` | Health check |
| GET | `/api/files` | List files |
| POST | `/api/files` | Upload raw file body; `X-File-Name` header contains URL-encoded filename |
| POST | `/api/files/{id}/share` | Create public download link |
| DELETE | `/api/files/{id}` | Delete file and its share links |
| GET | `/s/{token}` | Public file download; no admin token |

Example upload:

```bash
curl -X POST 'https://your-api.example.com/api/files' \
  -H 'Authorization: Bearer YOUR_ADMIN_TOKEN' \
  -H 'X-File-Name: example.zip' \
  -H 'Content-Type: application/octet-stream' \
  --data-binary '@example.zip'
```

## Current limitations and production checklist

This is a functional starter, not a hardened public multi-user cloud drive.

- One administrator token controls all management actions. Do not expose it or embed it in source code.
- Public share links do not currently expire or support passwords.
- Downloads are streamed from disk, so the whole file is not loaded into memory. HTTP range requests (resume/seek within downloads) are not implemented yet.
- The backend streams uploads to disk, but your reverse proxy and hosting provider may impose their own request-size/time limits.
- No chunk-resume upload support yet. A broken connection means the upload must be retried.
- Add rate limiting, audit logs, malware scanning, quotas, authentication per user, share revocation, and automated backups before opening it to the public.
- Run behind HTTPS. Do not run the admin API over plain public HTTP.
- Set `CORS_ALLOW_ORIGIN` to your exact frontend origin in production rather than `*`.

## Storage sizing

The default backend upload ceiling is 1 TiB per file, but this does **not** create 1 TiB of storage. Provision the disk yourself. Monitor free disk space and ensure the database and file directory are backed up together.
