# Jaunder

Jaunder is a single-binary, self-hosted social reader and publishing server.
This glossary captures the domain language unique to Jaunder so that code, docs,
and conversation stay consistent.

## Language

### Networking

**Transport Peer**: The direct network endpoint that opened a request's
connection to Jaunder: a TCP address, or a Unix socket peer, which has no IP. It
is the root of the trusted-proxy decision and remains distinct from any client
address reported through forwarding headers. _Avoid_: client address (the peer
may be a reverse proxy), real IP.

**Effective Client IP**: The IP address attributed to a request after walking
forwarding evidence only through explicitly trusted Transport Peers. Without
usable trusted evidence it is a TCP Transport Peer's IP; for a Unix socket peer,
or without a Transport Peer, it is absent. It is diagnostic context, not
authentication or authorization evidence. _Avoid_: real IP (the value is derived
under an operator-configured trust boundary), remote address (ambiguous with
Transport Peer).

### Registration

**Registration Policy**: The instance-wide rule for admitting new Users and
authorizing Invitation issuance. It is exactly `Closed` (nobody registers or
issues Invitations), `OperatorInvites` (an Invitation is required and only
operators issue one), `MemberInvites` (an Invitation is required and any
authenticated User issues one), or `Open` (anyone registers directly and
Invitations are unavailable). _Avoid_: `InviteOnly`, which hides who may issue
an Invitation, and using `Closed` to mean operator-issued registration.

**Invitation**: A single-use, expiring capability issued by an authorized User
and delivered directly to a prospective User. Holding a valid Invitation permits
registration only under an invitation-based Registration Policy; it does not
make the holder an operator. _Avoid_: invitation request (there is no public
request or approval queue), registration code.

### Media

**Media Upload Capability**: The instance-wide permission to create new Media
through either the web interface or the AtomPub Media Collection. When disabled,
existing Media remains readable and deletable, but every new upload is forbidden
and upload discovery is hidden. It is independent of maximum file size and user
quota. _Avoid_: upload limit (a byte limit is a quantity, not a capability), web
uploads (the policy is cross-protocol), magic zero.

### Background work

**Job**: A unit of work recorded durably so that it runs after the request or
operation that asked for it has ended, and survives a restart. It has a kind. It
may have a key, by which a newer Job of its kind replaces one still waiting, and
may expire. It can run more than once, so its effect can repeat. A finished Job
leaves nothing behind; one that fails is a Retriable Job or a Dead Job. A
failure has a **failure class**, from a fixed list, and may have a
**diagnostic**: free text for the operator, never traced. Syndication Feed
regeneration (`feed.regenerate`) and WebSub Publish Pings (`feed.publish`) are
Jobs, keyed by feed path. _Avoid_: task (in-process work that a stop can lose),
event (a record that something happened), message (what a mail Job sends).

**Retriable Job**: A Job that failed for good on its own but may still be worth
something. An operator can inspect its failure, put the cause right and redrive
it. It is kept for seven days. _Avoid_: dead letter, which the code still uses
for a Retriable Job until it is renamed (#2325).

**Dead Job**: A Job with no future value, because its expiry has passed or its
handler declared its failure unfulfillable. It is deleted, and only its log
record remains, showing what it held except its secrets. _Avoid_: dead letter (a
Dead Job is never kept to be redriven).

### Backups

**Backup Destination**: The operator-saved directory under which every backup is
written and retention pruning runs. A backup can only run once one is saved.
_Avoid_: backup path (that names one written backup), backup target (the table
set a backup covers).

**Backup Trigger**: What starts a backup run — the cron schedule, an operator's
**Back Up Now**, or a graceful shutdown. Every trigger does the same work
through the one **Backup Runner**, which allows a single run at a time. _Avoid_:
backup job type, backup mode (that names directory versus archive output).

### Presentation

**Local**: The public, viewer-independent web timeline at `/`, containing
currently published public Posts originating on the Jaunder instance. It is the
signed-out landing surface; a browser carrying an authentication marker
redirects to Home before Local content paints. _Avoid_: Home (the authenticated
publishing cockpit), feed (reserved for syndication).

**Home**: The authenticated publishing cockpit at `/app`, containing the current
User's own published Posts and inline composer. It is not a followed source or
reading timeline. _Avoid_: Feed (reserved for Syndication Feeds), Local (the
public instance timeline).

**Site Tagline**: The optional operator-controlled plain-text description of
Local. It appears in Local presentation and describes site-wide and site-tag
Syndication Feeds; it does not describe Home or an individual User's
publication. _Avoid_: Post summary, User bio, promotional hero.

**Style Contract**: The versioned semantic HTML surface shared by Jaunder's
built-in and custom public themes. It guarantees accessible source order,
landmarks, and named concept hooks, not incidental wrapper nesting or sibling
positions. _Avoid_: template API (themes cannot replace the document), DOM
snapshot (incidental structure is not contractual).

**Theme Package**: A portable, non-executable public theme containing a
versioned manifest, one CSS entry point that Jaunder validates and scopes, and
optional package-local font or raster-image assets. A custom stored Theme
Package belongs to the operator or one author; owner Media bindings remain
instance data and do not travel with it. _Avoid_: template, plugin, skin (the
package is CSS and assets, not code or a viewer preference).

**Bundled Theme**: A system-managed Theme Package supplied with Jaunder,
including Studio, Terminal, and Reader. It is selectable but not editable or
deletable in an author/operator catalog; choosing its name follows the version
supplied by the installed Jaunder release. It is distinct from application
styling that protects private surfaces and trusted controls. _Avoid_: special
stylesheet (a Bundled Theme is a Theme Package), owner theme (it is
system-managed).

### Publishing

**Post**: A unit of authored content owned by one local user, carrying a body in
a specific authoring format, an optional title, a slug, tags, and a publication
state (draft until published). An active Post is identified publicly by its
permalink; a Deleted Post releases that public identity while retaining its
internal Post ID. _Avoid_: Article, entry (reserve "Entry" for the AtomPub wire
object), note.

**Post Title**: The optional authored title of a Post, distinct from its
Rendered Title. When present it is non-blank and one logical source line: any
authored line separator, even at the edges, is invalid. Surrounding
non-line-breaking whitespace is trimmed; internal non-line-breaking whitespace
and case are preserved. Inline formatting such as HTML `<br>` is source markup,
not an authored line separator. _Avoid_: treating visual wrapping or rendered
markup as an authored newline, silently flattening an invalid title.

**Historical Post Permalink Alias**: A durable redirect source recorded when
remediation changes a Post's formerly canonical User-qualified date-and-slug
path. It points by Post ID so its destination follows the Post's current
canonical permalink, but it grants no visibility and is not an AtomPub Member
identity. _Avoid_: alternate slug (the alias is a historical path, not a second
editable Post name), redirect URL (the destination is derived, not stored).

**Post Shortcode**: A bounded, complete-line construct in Markdown or Org Post
source that asks Jaunder to render one supported provider-owned presentation
without storing generated markup. Unknown or invalid constructs remain literal,
and the native source round-trips unchanged. _Avoid_: shortcode engine (there is
no general template language), embed code (authors do not supply the rendered
iframe), Org macro (the behavior is not client-specific).

**Rendered Title**: A Post title's persisted, `ammonia`-sanitized, inline-only
HTML projection in the Post's authoring format. Web headings and markup-capable
Syndication Feed fields use it directly; plain-text feed fields derive readable
text by stripping that projection with `ammonia` and decoding entities with
`html-escape`. CSR trusts server-authored Rendered Title bytes exactly as it
trusts rendered body HTML. The authored Post title remains canonical for
editing, slugs, metadata, and AtomPub. _Avoid_: formatted title (does not name
the persisted projection), rendered heading (the heading also contains
presentation-owned structure).

**Media Record**: One persistent per-user record for one exact stored media
identity, representing media its user controls in their library. A qualifying
Post reference may materialize its author's independent record from an existing
source row; it never pins or transfers control of another user's record. It
persists until its owner explicitly deletes it. _Avoid_: treating a Post
reference as ownership of another user's Media Record.

**Default Post Format**: A per-user preference naming the authoring format
(`Markdown`, `Org`, or `Html`) used as the web composer's default and as the
interpretation for AtomPub `type="text"` content. Real HTML
(`type="html"`/`xhtml"`) always overrides to `Html` regardless of this setting.

**Site Default Audience**: The operator-controlled instance-wide fallback used
when a new Post has no explicit audience and its author has no User Default
Audience. It is exactly `Public`, `Subscribers`, or `Private`.

**User Default Audience**: A User's optional override of the Site Default
Audience for their newly created Posts. It is exactly `Public`, `Subscribers`,
or `Private`; leaving it unset means “use the Site Default Audience.” Named
Audiences are excluded because their independent lifecycle could otherwise
silently invalidate or change the meaning of the default.

**Effective Default Audience**: The audience resolved for a new Post that has no
explicit audience: its author's User Default Audience when set, otherwise the
Site Default Audience. It never changes an existing Post. _Avoid_: Default
Audience without a qualifier when discussing stored configuration, because it is
ambiguous between the site and user settings.

**Deleted Post**: A locally authored Post retained under a deletion tombstone
but absent from active web, Syndication Feed, and AtomPub Collection surfaces.
Deletion is not physical erasure. _Avoid_: using Deleted Post for inbound
deletion activity or promising purge.

**Post Revision**: An immutable prior full-state snapshot of a locally authored
Post, readable only by its owner. Distinct from an AtomPub **Entry** and from
inbound `ajr_entry_versions`. _Avoid_: edit event (a no-op write creates no
revision), backup (revisions are included in backups but are not backups).

**Management Selection Snapshot**: The exact, owner-scoped set of Post IDs and
mutation versions confirmed for one Manage Posts bulk operation. It does not
re-run filters during execution, absorb later matching Posts, or silently drop a
stale, Deleted, missing, or foreign target. _Avoid_: saved filter (the snapshot
is immutable mutation intent, not a reusable query).

**App Password**: A named, individually-revocable credential a user mints for a
non-browser client (e.g. MarsEdit) to authenticate against machine-facing APIs.
It is not the user's login password; it is an opaque token presented as the
password in HTTP Basic auth. _Avoid_: API key, access token (it reuses
session-token infrastructure but is user-facing as a "password").

**Passkey**: A named, independently revocable WebAuthn credential a User enrolls
for browser sign-in. It is a discoverable public-key credential that lets the
authenticator identify the account and must verify the User; it neither replaces
the account password nor authenticates machine-facing APIs. _Avoid_: security
key (Passkeys may be synced), passwordless account (password recovery remains),
Session (a successful Passkey assertion creates a Session).

**Username**: A case-insensitive local account identifier accepted as ASCII
`[a-z0-9_-]+`. Input is normalized to lowercase; that canonical form is stored,
compared, serialized, displayed, and used in URLs. _Avoid_: preserving case as a
second username identity or pre-normalizing outside the Username boundary.

**Display Name**: An optional, current human-readable label for a User. It is
shown alongside the User's canonical Username but never replaces that identity
in URLs, lookup, comparison, or protocol credentials. Casing is preserved, and
changing it changes how all of the User's Posts are presented. _Avoid_: treating
a Display Name as a second Username or as a per-Post publication snapshot.

**Content License**: A User's current publication-wide rights choice for all of
their Posts: All Rights Reserved, CC0, or one of the six Creative Commons 4.0
licenses. It applies retroactively and is not captured or overridden per Post.
_Avoid_: Post License, custom license text, license snapshot.

**Copyright Declaration**: A public Post's rights attribution, combining its
immutable creation year, its author's current Display Name (or Username), and
the author's current Content License. _Avoid_: site copyright (there is no
site-wide rights holder), publication-year notice.

### AtomPub (RFC 5023)

**Member** / **Entry**: The AtomPub wire representation of a single resource in
a Collection — an Atom `<entry>` XML document. In Jaunder, a Member Entry maps
to exactly one **Post**. _Avoid_: using bare "Entry" to mean a Post; an Entry is
the protocol serialization of a Post.

**Collection**: An AtomPub-addressable, paginated set of Members. In Jaunder, a
user's Collection is their set of active Posts; Deleted Posts are omitted.

**Service Document**: The AtomPub discovery document (`app:service`) that
advertises a user's available Collections and the media types each accepts.

### Syndication

**Syndication Feed**: The public, unauthenticated Atom/RSS/JSON feed consumed by
arbitrary feed readers. Always serialized as rendered HTML. Distinct from an
AtomPub **Collection**, which is authenticated and editor-facing. _Avoid_:
calling this "the feed" without qualification when an AtomPub Collection is also
in play.

**WebSub Publish Ping**: An outbound `hub.mode=publish` notification from
Jaunder as publisher to the configured **WebSub Hub**, naming a Syndication Feed
URL as its topic. It announces a representation change but carries no content.
_Avoid_: bare WebSub when publisher-side notification could be confused with the
planned inbound WebSub subscription leg; bare hub when the WebSub Hub could be
confused with Jaunder's planned hub architecture.

**`feed_*` scope**: The `feed_*` identifier family — `feed_url`, `feed_cache`,
`feed_jobs` and the `feed.*` Job kinds (`feed.regenerate`, `feed.publish`) —
refers **only** to syndication feeds (RSS, Atom, JSON Feed), and only on the
**outbound** side (Jaunder producing its own feeds). "Feed" is not a synonym for
a publication, a followed source in general, or an inbound reading timeline;
ActivityPub actors and AT records are **not** "feeds." _Avoid_: treating
`feed_url` as a universal publication/source identity — identity is per-entity.

**`ajr_*` scope**: The **inbound** syndication family (**A**tom / **J**SON Feed
/ **R**SS ingestion — `docs/feed-reading.md`): `ajr_feeds` (followed fetch
units), `ajr_follows`, `ajr_fetches`, `ajr_entries`, `ajr_entry_versions`,
`ajr_channel_versions`. "ajr" is unfamiliar but unambiguous — deliberately
distinct from the outbound `feed_*` family so an identifier's direction is
always legible. _Avoid_: `feed_*` names for inbound machinery, and
"subscription" naming for follows (the outbound `subscriptions` table is
_subscribers to me_).

### Clients

**Protocol Client**: Third-party software that talks to Jaunder over an open
protocol: a feed reader consuming a **Syndication Feed**, or an AtomPub editor
(MarsEdit, the Emacs client) working a **Collection**. May be consumer-facing or
owner-facing, but always confined to the protocol surface. _Avoid_: bare
"client" for these — unqualified "client" is reserved for software running the
planned `jaunder-client` runtime (see `docs/hub-architecture.md` §8).

**Local Post Link**: A relative Org file link from one locally managed Post to
another Post file in the same configured Jaunder root. The path must resolve
exactly; the Emacs Protocol Client never searches for a matching filename. The
local source keeps the relative link, while publication uses the target Member's
server-advertised public URL; pull restores the relative form only when local
ID, slug, filename, and remote Member identity agree exactly. _Avoid_: deriving
a permalink from a filename or slug, searching for a target, treating an invalid
`.org` link as Media.

**Local Media Copy**: A durable media file downloaded by the Emacs Protocol
Client into a configured root's `local-media/` directory so a pulled Post is
previewable offline. It is verified against the serving Jaunder instance and
content hash, may be reused across Posts, and must travel with the Post files
during backup or synchronization. It is managed content, not an evictable cache.
The configured root is trusted, author-owned local state; symlinks are rejected
during path creation and immediately before mutation, while replacement after
that final check is outside Emacs Lisp's dirfd-free threat model. _Avoid_:
cache, external media (the source is the configured Jaunder instance), temporary
download.

**Markdown Pull Semantics**: The Emacs Protocol Client uses pinned upstream
`cmark-el` as the authority for CommonMark link, image, autolink, code, raw
block, container, fence, and paragraph semantics. Jaunder maps only bounded
block source positions back to exact destination spans; it does not maintain a
second CommonMark parser.

## Relationships

- A **User** _is_ the publication: there is deliberately no
  blog/site/publication entity, and Posts group only by their author.
- A **User** owns one publishing **Collection** of **Posts**.
- A **User** has exactly one canonical **Username**.
- An AtomPub **Member Entry** is the wire form of exactly one **Post**.
- A **User** may hold many **App Passwords**, each revocable independently.
- A **User** may hold many **Passkeys**, each revocable independently; a Passkey
  authenticates the browser and then creates an ordinary **Session**.
- A **Post** appears in two unrelated Atom surfaces: the public **Syndication
  Feed** (as rendered HTML) and the user's AtomPub **Collection** (in native
  source form for lossless round-trip).

## Flagged ambiguities

- "Entry" is overloaded: in AtomPub it is the XML wire object; in casual use it
  can mean a Post. Resolved: **Post** = the stored domain object;
  **Entry/Member** = its AtomPub serialization.
- "Feed" is overloaded: the public **Syndication Feed** (HTML, for readers) and
  the AtomPub **Collection** feed (native source, for editing) are different
  documents with different audiences. They are deliberately separate
  serializers, not one shared path. A **third sense to avoid**: the
  inbound/normalized _reading timeline_ is also loosely called a "feed," but it
  is not a syndication feed and carries no `feed_*` naming — `feed_*` is
  syndication-only (RSS/Atom/JSON).
- "Blog" names nothing: there is no blog entity — the **User** is the
  publication (see Relationships). Do not introduce one casually.
- "Client" is overloaded: feed readers, AtomPub editors, and the planned rich
  apps are all casually "clients." Resolved: **Protocol Client** = third-party
  software on an open protocol; unqualified "client" = software running the
  planned `jaunder-client` runtime.
- "Dead" is overloaded in the code until #2325: a `job_queue` row whose status
  is `dead`, a `DeadLetter`, and `jaunder job-queue dead-letters` all mean a
  **Retriable Job**. Resolved: **Dead Job** = a Job deleted with no future
  value; it has no row and appears only in the logs.
