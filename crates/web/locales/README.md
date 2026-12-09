# The interface's languages

Polybius's interface is written in English, in the code, and shown in the language each person chooses (Settings, Profile, "Language": Automatic follows the browser). Each other language is one file here, `<code>.json`: a flat JSON map from each English sentence, exactly as the code writes it, to its translation. The files are built into the client (`src/i18n.rs`); English needs none.

## Adding a sentence

1. In the code, wrap each sentence a person reads in `tr("…")` (Rust, `crate::i18n::tr`), a sentence with something in it in `trf("Idle for {time}", &[("time", &span)])`, and a count in `plural(n, "{n} file", "{n} files")` (or `pluralf` when the sentence holds more). Always a literal, so the test can find it: a whole sentence, never pieces glued together, since another language may order them otherwise.
   A short word with two meanings ("Open", a pull request's state, and "Open", a button) takes what it is said of before a `|` in its key, so that each has its own translation: `in_context(tr("pull request|Open"))` shows "Open" in English.
2. In a JavaScript island (`public/`), use the island's `tr("…")`, which reads the same translations (`window.polybiusStrings`); write the sentence in double quotes.
3. Add the sentence and its translation to each file here. `cargo test -p polybius-web i18n` fails while a sentence has no translation, or while a translation drops a `{name}` or breaks the typography below; it fails too on a translation no code uses any more (remove it; it comes back with the code that says it again).

Names (people, channels, files, the workspace) and what people write are not translated.

## Polybius's own sentences, from the server

What Polybius says itself in a conversation (a notice of how the agent's work ended, where its commits went, how an update goes) is kept with its words (`polybius_protocol::words`): its English sentence with its `{name}` places, and the values to put there (names, branches and commits as they are; a step or a reason as a sentence of its own, translated too). Each reader's client says it in their language through the same files: the English sentence is the key, as it is for `tr`. The message's text stays the English, for the agents and for clients that do not know the words; a notice from before the words were kept shows its text as it was.

1. In the server, write each such sentence as a literal given to `words("…")`, its values with `.with("name", value)`, and a count with `counted(n, "{n} commit", "{n} commits")` (and `.with` for its other places). Whole sentences, as for `tr`: another language may order them otherwise.
2. When English says one and several alike but another language does not ("a 3-hour limit"), the sentence for several names what it is said of before a `|`: `counted(n, "{n}-hour", "several|{n}-hour")`. English leaves it out.
3. A refusal the API answers with is such a sentence too: written as a literal (`ApiError::Forbidden("Only its author can edit it.".into())`) it is its own key; with values, `ApiError::NotFound(words("{path} does not exist.").with("path", path))`. The answer keeps its English (`error`), says what kind of refusal it is (`code`: `forbidden`, `not_found`…) and, when it holds values, its words, which the client says in the person's language. A sentence made with `format!` cannot be translated: it shows in English.
4. A phrase the server sends as it is, the name of a choice say, is written `phrase("Low")`; the client finds it by its English.
5. Add each sentence and its translation here, as for the client's own. The same test reads the server's and the protocol's sources (`words(`, `counted(`, `phrase(` and the refusals written as literals, outside tests and comments) and fails while one lacks a translation.

The server says the same sentences itself in what reaches a person with no page of theirs open, their notifications: it reads these files when it is built (`crates/server/src/languages.rs`), and uses the language chosen in their profile (English when they let the browser choose, which it cannot see). A new language's file is added to its list there too.

The whiteboard (Excalidraw) has its own strings: `crates/web/whiteboard/src/index.jsx` maps the interface's language to Excalidraw's (`fr` to `fr-FR`), and `crates/web/whiteboard/build.mjs` keeps that language's strings in the bundle; a new language is added to both, and the bundle built again (`npm ci && npm run build` there).

## Adding a language

1. Add it to `Language` in `src/i18n.rs`: its code, its name in itself, its file and its plural rule.
2. Add `<code>.json` here, with every sentence of `fr.json`'s (the same keys), and a section below for its words.
3. The test checks the new file as it checks `fr.json` once it is listed there.

## French (`fr.json`)

Plain, short French, as the English is: "vous" for the person, a capital on the word opening a phrase, the ellipsis as one character ("Envoi…") for what is under way. A non-breaking space (U+00A0) goes before `:`, `;`, `?` and `!`, and inside « ». The apostrophe is the typographic one (’). Sentences addressed to the person avoid gendered forms (rephrase rather than write "connecté(e)"). Dates and times come from the browser (`Intl`) in French, so the clock is 24-hour. Large counts said shortly (`i18n::compact`: a context window, tokens used) take the SI symbols after a narrow no-break space (U+202F): "200 k", "1,5 M" (English "200K", "1.5M").

The words Polybius uses, and their French:

| English | French |
| :-- | :-- |
| workspace | espace de travail (or espace, when short) |
| channel | canal (pl. canaux) |
| conversation, direct conversation | conversation, conversation directe |
| thread | fil |
| message, voice message | message, message vocal |
| draft | brouillon |
| party (anyone in the workspace), Parties | participant, Participants |
| head (role) | responsable |
| lead (role) | référent |
| member (role) | membre |
| agent, subagent | agent, sous-agent |
| admin (access to the server) | administrateur |
| online, idle, offline | en ligne, inactif, hors ligne |
| wake-up (an agent's scheduled start on its own) | réveil |
| notes, files, folder | notes, fichiers, dossier |
| canvas (whiteboard) | canevas |
| page | page |
| repository, branch, commit, merge | dépôt, branche, commit, fusionner |
| pull request | pull request |
| update (Polybius) | mise à jour, mettre à jour |
| settings | paramètres |
| sign in, sign out | se connecter, se déconnecter |
| username | nom d’utilisateur |
| device: phone, laptop, desktop | appareil : téléphone, ordinateur portable, ordinateur de bureau |
| terminal, server | terminal, serveur |
| upload | envoyer, envoi |
| save | enregistrer |
| unread | non lu |
| ticket, tickets (a list's), rank | ticket, tickets, rang |

Common words, the same everywhere: Cancel "Annuler", Save "Enregistrer", Close "Fermer", Done "Terminé", Back "Retour", Open "Ouvrir", Add "Ajouter", Remove (from a list, a channel) "Retirer", Delete (for good) "Supprimer", Edit and Change "Modifier", Rename "Renommer", Copy "Copier", Copied "Copié", Send "Envoyer", Reply "Répondre", Search "Rechercher", Try again "Réessayer", Loading… "Chargement…", Saving… "Enregistrement…", Uploading… "Envoi…", Choose "Choisir", More "Plus", Show "Afficher", Hide "Masquer", Stop "Arrêter", Allow "Autoriser", Deny "Refuser", Approve "Approuver", None "Aucun".

Activity words, one word each, every one a verb in the third person, as they show beside a name: Writing… "Écrit…", Recording… "Enregistre…", Attaching… "Joint…", Thinking… "Réfléchit…", Chatting… "Discute…", Grinding… "Bûche…", Huddling… "Délibère…", Collaborating… "Collabore…"; and the kind of tool an agent uses: Reading… "Lit…", Editing… "Modifie…", Executing… "Exécute…", Searching… "Cherche…", Browsing… "Navigue…", Delegating… "Délègue…", Planning… "Planifie…", Remembering… "Mémorise…", Compacting… "Compacte…" (its context summarised), Working… "Travaille…". Presence: "Idle for 5 min" is "Inactif depuis 5 min", "Last online 3 h ago" is "En ligne il y a 3 h".
