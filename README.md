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

Then open `http://127.0.0.1:8080`. Without `ADDR`, the program listens on port 80 on all addresses.

`docker-compose.yml` is an example setup with nginx in front. Change the paths and names to your own.
Copy the built program to `/srv/appdata/omniread/bin` before you start it.

The app has no sign-in. Keep it on a private network. Do not open it to the internet.

## Checks for new chapters

The program does not check for new chapters by itself. Something outside, such as a timer, must send
`POST /api/auto/check` with the header `X-Automation-Key`. The value must be the text in the file
`automation.key` in the data folder (`DATA_DIR`). If the file is missing or empty, every request is refused.

```
curl -X POST -H "X-Automation-Key: $(cat data/automation.key)" http://127.0.0.1:8080/api/auto/check
```

## Settings

See `.env.example`.
