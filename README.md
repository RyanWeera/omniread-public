# Omniread

A self-hosted library and reader for comics, manga, webtoons and books. It has one user and no sign-in.

This is a cleaned public copy of a private project.

## What it does

- Keeps three shelves (reading, watchlist, completed) and moves titles between them as you read.
- Built-in sources: MangaDex (public API), Project Gutenberg and your own CBZ, ZIP, EPUB, text and HTML files.
- Runs extra sources through a Suwayomi server (optional).
- Imports a Paperback backup or a typed list of titles.
- Saves chapters on the server as CBZ files.
- Finds a cover for each title (MangaDex, AniList), or draws one.

## What was taken out

Readers for some other web sources, internal notes and private server details are not part of this copy.

Only use sources that you have the right to use.

## Stack

Rust (tiny_http, ureq, rusqlite, serde_json, zip), plain JavaScript and CSS. nginx and Docker Compose for the
example setup.

## Build and test

```
cargo build --release
cargo test
node --check site/app.js
```

The tests of the save queue need the `df` command. On Windows, run them from Git Bash.

## Run

```
ADDR=127.0.0.1:8080 DATA_DIR=./data BOOKS_DIR=./books SAVED_DIR=./saved ./target/release/omniread
```

Then open `http://127.0.0.1:8080`. Without `ADDR`, the program listens on `127.0.0.1:80`, so only this
computer can open it.

`docker-compose.yml` is an example setup with nginx in front. Change the paths and names to your own.
Before you start it:

1. Build the program for Alpine Linux, because the example runs it in an Alpine container. A normal Linux build
   does not start there. The result is `target/release/omniread`:

   ```
   docker run --rm -v "$PWD":/src -w /src rust:1-alpine sh -c "apk add --no-cache musl-dev gcc && cargo build --release"
   ```

2. Make the folders `bin`, `data`, `books` and `sources` in `/srv/appdata/omniread`, and the folder
   `/srv/omniread-saved`.
3. Copy the program to `/srv/appdata/omniread/bin/omniread` and `nginx.conf` to
   `/srv/appdata/omniread/nginx.conf`.
4. Give `data`, `books` and `/srv/omniread-saved` to the user in the `user:` line of `docker-compose.yml`. Give
   `sources` to user 1000, which the Suwayomi container uses.

To open it from other devices, set two things:

- `ADDR` to an address that they can reach, for example `0.0.0.0:8080`.
- `ALLOWED_HOSTS` to every name and address that you type in the browser, without the port and with commas
  between them. The default is `localhost,127.0.0.1`. Every other name gets error 403.

With the Docker Compose example, set the same names in `ALLOWED_HOSTS` and in `server_name` in `nginx.conf`.

An own file can be up to 256 MB. To change that, set `MAX_UPLOAD_MB`, and with nginx also
`client_max_body_size` in `nginx.conf`. A backup that you import can be up to 64 MB.

The app has no sign-in. Keep it on a private network. Do not open it to the internet. It refuses changes that
come from a page of another web site, but everybody who can reach it can use it.

## Checks for new chapters

The program does not check for new chapters by itself. Something outside, such as a timer, must send
`POST /api/auto/check` with the header `X-Automation-Key`. The value must be the text in the file
`automation.key` in the data folder (`DATA_DIR`). If the file is missing or empty, every request is refused. The name in the address must be in `ALLOWED_HOSTS`.

```
curl -X POST -H "X-Automation-Key: $(cat data/automation.key)" http://127.0.0.1:8080/api/auto/check
```

## Settings

See `.env.example`.
