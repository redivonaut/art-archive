# Art Archive

A private, local, tag-first dashboard for archiving fan art on your HDD. Inspired by
Danbooru's metadata model, but single-user, offline, and with real folder organization.

## Run it

- Double-click **`start.bat`**, or
- Run `node server.js` and open <http://localhost:8787>

No installs, no dependencies, no account, no internet required.

## How it works

- Media is stored on disk in a folder tree you control, by default:
  `archive/<series>/<artist>/<filename>`
- Metadata (tags, notes, ratings, collections, wiki pages, file locations) lives in `data/archive.json`.
- Settings live in `config.json`.
- Nothing is uploaded from your archive. The only exception is the optional
  **Link** import, which fetches a public post/image from the internet.

## Adding media

1. **Add media** — drag & drop images/videos from your desktop, or pick files.
2. **Folder** — scan a folder on this PC (including subfolders). Subfolder names are
   used to infer series and artist. Choose *Move* to clear the source files.
3. **Link** — import from a Twitter/X post or a direct image URL (see below).
4. Exact duplicates are detected by SHA-256 hash and skipped by default.

## Importing from a link

Use the **🔗 Link** button in the top bar:

1. Paste a post URL (e.g. `https://x.com/artist/status/123456789`, `twitter.com`,
   `fxtwitter.com`, `fixupx.com`, or a `pbs.twimg.com` image URL) and click **Fetch**.
2. The app shows every image/video in the post at full resolution, plus the detected
   handle. Uncheck anything you don't want.
3. Fill in series, character tags, rating, notes, etc. — the artist field is prefilled
   with the handle, and the source link is kept automatically.
4. Click **Import**. Files are saved to `D:\Archive\<series>\<artist>\<filename>`.

X/Twitter pages are JS-walled, so resolving a post uses the public FxTwitter API
(`api.fxtwitter.com`) to read the original `name=orig` media URL and author handle.
If that service is unreachable, the app falls back to reading the page's own meta tags.
This needs an internet connection; your archive, metadata and settings still stay
local, and nothing from your collection is uploaded. If you dislike third-party
resolvers, paste a direct `pbs.twimg.com/media/...` image URL instead.

Every imported item stores its **source link, handle, author name and post text**.
You can open the original from **Media details → Source**, and search with
`source:artistname` or `source:x.com`. All fields remain editable afterward.

## Tag-first organization

Tags are categorized like Danbooru:

| Category | Color | Typical use |
|---|---|---|
| Artist | pink | Artist name |
| Copyright / Series | purple | Fandom, series, game |
| Character | green | Character names |
| General | blue | Everything else |

Artist and series tags are detected automatically. Set character/general tags in
**Settings → Tag categories** (or in a wiki page). Click any colored tag to search it.

### Suggestions while tagging

You rarely need to type a name twice. Once a series, character, artist or general tag
is in the archive (or in a wiki page), it is suggested everywhere:

- **Tags** fields in *Add media*, *Link import*, *Media details* and *Bulk mode* show a
  typeahead list with the category and item count. Arrow keys + Enter or click to pick.
  Picking a character inserts `character:name`, a series inserts `series:name`, etc.
- **Series** and **Artist** fields offer the names already known to the archive.
- Wiki **aliases** are suggested too — typing `usagi` can complete `sailor_moon` if
  you added `usagi` as an alias on that character's wiki page.
- The main search box autocompletes the same pool, including aliases.

### Wiki pages

The **📖 Wiki** section is a Danbooru-style tag encyclopedia. Each entry has a canonical
name, a type (artist, series, character or general), other names/handles (aliases),
profile or reference links, notes, and a gallery of everything in the archive tagged
with it. Aliases work as search terms: `char:usagi` finds items tagged `sailor_moon` if
`usagi` is listed as an alias.

Wiki pages are **created automatically** when you import an artist, series or tag from
link/source metadata. New entries start as stubs — open one from the sidebar 📖 icon,
from **Media details → Artist**, or from the Wiki index, then fill in the details.
Renaming a wiki entry updates the matching artist/series/tags on every item.

### Search syntax

```
char:sailor_moon                 character tag
artist:yume                      artist name or artist tag
series:sailor_moon               series (also copy:, fandom:)
tag:"blue dress"                 any tag, exact phrase
rating:s | rating:q | rating:e    safe / suggestive / explicit
fav:yes                          favorites
collection:<id>                  items in a collection
source:x.com                     source link, handle or author
-word                            exclude
plain words                      title, notes, filename, tags
```

Combine freely: `series:sailor_moon char:sailor_moon -rating:e`. Autocomplete appears
as you type.

## Extra features

- **Collections** (pools) with per-item membership
- **Content ratings** with filters, plus star ratings and favorites
- **Bulk mode** — select many items to add/remove tags, set ratings, add to collections, delete entries
- **Reorganize** — after changing the folder template, move all files to the new layout
- **Show in folder** — open the actual file in Windows Explorer
- Wiki pages for artists, series, characters and general tags, with aliases and galleries
- Grid and list views, sorting, search, keyboard-friendly autocomplete

## Configuration

In **Settings** you can change:

- Archive folder (relative to the app, or an absolute path like `D:\Fanart`)
- Folder layout template — tokens: `{fandom}`, `{artist}`, `{title}`, `{tag}`,
  `{name}`, `{ext}`, `{filename}`, `{year}`, `{date}`, `{type}`, `{contentRating}`
- Default series / artist / content rating
- Duplicate handling (skip or keep both)

## Data safety

- Importing from the file picker **copies** files. Folder import defaults to copy too.
- Deleting an entry keeps the file unless you check *Delete file too*.
- `data/archive.json` is the metadata database — back it up if you want.
- Changing the folder template does not move existing files until you click *Reorganize*.

## Port

Default port is 8787. Override with `PORT=9000 node server.js`.
