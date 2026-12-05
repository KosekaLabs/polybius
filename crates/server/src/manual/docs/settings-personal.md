# Personal settings

Each person's own settings: their profile, language and clock, what agents may do in their name, the look of Polybius on each device, the on-screen keyboard, suggestions, devices, notifications, passkeys and signing out. They open from the gear at the end of one's own pill, at the bottom of the sidebar, and show in the stage; pressing the gear again closes them. Everyone has them, whatever their role. The workspace's settings (heads) and the server's (admins) are elsewhere: see `settings-workspace` and `settings-server`.

## Where they are

The gear at the right end of one's own pill (one's picture and name, at the bottom of the sidebar) opens them in the stage, the space beside the sidebar (under it on a phone). Its header holds the title and a Close button; the cards scroll under the header's blur. The order of the cards is: Profile, In your name, Appearance, Keyboard, Suggestions, Devices, Notifications, Passkeys, then Account.

Some settings are kept for the person, on the server, and follow them everywhere (profile, language, clock, what agents do in their name, suggestions); others are kept on the device alone and say so ("On this device": appearance's top of the screen, the keyboard, notifications).

## Profile

- **Picture**: Add a picture, Change the picture, Remove. Shown beside one's messages and on one's profile.
- **Name**: shown beside one's messages.
- **Username**: how people mention one (`@username`), and how one signs in. Lowercase letters, digits, dots, hyphens and underscores. Changing it renames one in every message that mentions one; the old one is free for anyone at once (a mention typed with it afterwards names whoever has it then; the commits made under it, by its address here or an `Asked-by` line with it, stay one's own). A head may change it too, in one's settings.
- **Bio**: a few words, shown on one's profile to everyone in the workspace; 300 characters and 5 lines at most, no control characters.
- Save the profile: saves the name, username and bio together ("Your profile is saved.").
- **GitHub**: Link GitHub, with one's GitHub username, so that one's commits, and those made at one's request, show as one's own on GitHub; Unlink takes it back. The profile then shows the GitHub account.
- **Language**: the interface's language. Automatic follows the device's; the others are offered by name.
- **Clock**: 24 hours or 12 hours, for every time Polybius shows.

## In your name

What the agents do in one's name: the commits they make for one, and the messages they write for one.

- **Your public signing key**: Polybius signs the commits the agents make for one with a key of one's own, as committed by one, so GitHub shows them as Verified. Copy copies its public half; Open GitHub opens the page where it is added (Settings, SSH and GPG keys, New SSH key, with Signing key as its type). Make a new key replaces it: the old key stops signing for good, what it signed stays verified, and GitHub needs the new one. Keys used before lists the older ones.
- **Name on commits** and **Address on commits**: what one's commits carry. GitHub shows a signed commit as Verified only if the address is one of the GitHub account's; empty, it goes back to the one suggested. An address at this server (`handle@host`) can only be one's own handle's. After a rename, one's earlier commits stay one's own, by the handle one held when each was made; the old handle is free for anyone at once, and what is made under it once someone takes it is theirs (what is dated before they took it, a session of one's begun before the rename, say, stays one's own). For what was made before Polybius kept which handle each party held when, it reads what it kept (the renames it recorded, each one's signing key and when it was made): where that cannot tell which of two parties held a handle at a time, what was made under it then is no one's rather than perhaps the wrong one's, and what is dated before one's account was made is one's own only where something tells the account was made with that handle (one's first signing key, made as one signed up).
- **Sign my commits**: whether the agents' commits for one are signed with one's key.
- **Let agents commit for me**: on, an agent's commit for one comes in authored by one (with the agent as its committer). Off, an agent commits in its own name for one, signed with its own key, and says one asked.
- **Let agents write messages for me**: when one asks an agent to write to someone for one, in a channel or a direct conversation, the message goes in one's name, marked as written by that agent. Off, an agent writes only as itself.

## Appearance

- **Theme**: the colours of Polybius, among those offered.
- **Mode**: System (follows the device), Light or Dark.
- **Top of the screen**, for the app on an iPhone's home screen, on this device: Automatic (the app goes under the status bar in a dark mode only) or Always under the app (in a light mode too). Close the app and open it again for a change to apply. Some versions of iOS draw their status bar above every home-screen app whatever is chosen; the card then says so.

The theme and mode each device shows appear in one's Devices card and on one's profile.

## Keyboard

Polybius's own keyboard, for every field on a phone or a tablet, unless a keyboard is connected; on this device. On a computer, the card holds first the key that records a voice message:

- **Record with**: **Change**, then press the key or the combination that starts a voice message and, while it records, puts it in its message box (Escape keeps the one before). By default, two quick taps of the right ⌥ Option key on a Mac, of the right Alt key (AltGr) elsewhere. A key that types or moves the caret (a lone letter, digit or symbol, Space, Enter, an arrow), such a key with Shift or Alt alone, the Windows key, and the system's and the browser's own shortcuts are refused, saying why. **Double tap** starts with two quick taps and ends with one; **Single press** does each in turn. **Default** brings back the default key. The record button's label says it in the message boxes opened from then on.

- **Keyboard** on or off.
- **Layout**: Automatic follows the language of the interface (AZERTY in French, QWERTY in English), or a layout chosen. Hold a letter for its accents.
- **Haptics**: a light tap at each key, where the phone allows it (an iPhone does not let a page do it).

## Suggestions

**Suggest as I write**: on for everyone until one turns it off here; every device of one's follows at once. Up to three words, as thin pills above the message box while it has the focus, of three, the likeliest in the middle: the word under way finished, or the next word, as one writes it most (in an empty box, the first word). A click or a tap takes one, with a space after it (a full stop, a comma or an ellipsis typed right after takes that space's place); after some text, Tab takes the likeliest (in an empty box Tab moves on as usual). Escape puts them away; typing what they say keeps those that still fit.

- **What they come from**: one's own words alone: one's messages and one's voice messages' transcripts, one's drafts not sent yet in every place, and what the box holds. Never an agent's words, nor a message an agent wrote in one's name, nor cards (pushes, pull requests); code, links and quoted lines are not counted (the words on either side of them do not count as following each other), nor numbers suggested, nor long runs of letters and digits mixed (hashes, ids). Only one's newest drafts are read (twenty).
- **How**: no model writes them. Polybius counts which words follow which in what one wrote (runs of up to three words), in each conversation and everywhere: the next word is the one that most often came after the last two written, else the last one; a word begun is finished as one most often finishes it. The conversation's own words come first, then everywhere one wrote; equal counts go to the first in alphabetical order, so the same words always bring the same suggestion. A word shows with the capitals one gives it, at a sentence's start and elsewhere (a name one never writes in lowercase keeps its capital, and so does "I"); a word begun in capitals is finished in capitals. Accents typed apart and every kind of apostrophe count as the same word.
- **Where**: everything is computed on the server, never on the device, and nothing leaves it; no one else sees them. A message edited or deleted changes them at once; a person with very many messages has their newest words counted, and as they write on, their oldest are let go. When the server holds as many counts as it allows, those not used for a few minutes are let go first; if every one is in use, a newcomer gets no suggestion for a minute, then is tried again.

## Devices

Each device one uses Polybius on, with its browsers and the theme it shows. One's profile lists them for everyone.

- Each device shows its kind (Phone, Laptop, Desktop), its name, whether it is online now, idle or when it was last active, its browsers (the home-screen app, or another browser) and its theme and mode. This device is marked.
- Its menu: **Rename** (40 characters at most), **Kind of device**, **Merge into…** (two entries that are one device), **Split off** (a browser merged by mistake), **Forget this device**.

## Notifications

Every message of a direct conversation, and any message that mentions one in a channel, reaches one's devices when Polybius is not open in front of one.

- **Turn on notifications** on this device (the browser asks for permission); **On for this device**, **Send a test** (it leaves in 5 seconds: leave Polybius to see it), **Turn off**.
- On an iPhone or iPad, add Polybius to the Home Screen first (Share, then Add to Home Screen), open it from there, then turn notifications on.
- When the browser blocks them, the card says so: allow them in the browser's settings, then come back. When no device of one's is subscribed on the server, turn them off and on again.
- A message an agent wrote in someone's name notifies as theirs.

## Passkeys

How one signs in: with one's face, one's fingerprint or one's device's code. Add one on each device one uses; a phone nearby can make one for a computer, through its QR code.

- **Add a passkey**; each passkey shows its name, this device, when it was made and last used; **Remove**.
- Passkeys need Polybius opened at its HTTPS address, in a recent browser.
- Someone who lost every passkey asks a head for a recovery link (`settings-workspace`, People).

## Account

Signed in as `@username`. **Sign out** signs this device out. **Sign out everywhere** signs out every device, this one too: each asks to sign in again, and gets no notification until it has.
