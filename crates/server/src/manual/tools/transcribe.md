Use it when a voice message's transcript looks wrong or cut short, or when someone asks what an audio or video file says: a meeting's recording, an interview, a screen recording's narration.

The server's speech model (Parakeet Redux) writes it down, on its processor, as the admins set it up: nothing leaves the server. It finds the language spoken by itself, among some twenty-five European ones.

Two ways. `message` alone: that message's voice recordings heard again. It answers `message`, `in`, `model` and `voice`, each recording with `name`, `length`, `kept` (the transcript the message shows) and `heard` (this one). The message keeps its own transcript: its sender corrects theirs. Or a file: one of a message's files (`message` and `file`, its name as `read` shows it) or one in your own folders (`path`); MP3, M4A, MP4, MOV, MKV, WebM, Ogg, WAV, AIFF, FLAC and the like. A file is heard an hour at most at a time, in parts of about five minutes, each with where it starts (`at`); `from` and `to` (seconds, `m:ss` or `h:mm:ss`) choose another stretch, and the answer (`from`, `to`, `length`, `parts`) says where to go on from. Files up to 2 GB.

Polybius keeps none of it: write the text wherever the work needs it, when the person you work for wants it kept. It takes the server's processor about half a minute per minute of sound, and voice messages are heard between two parts. Only a message the person you work for can see too.

Example: `transcribe` with `message` 4612 → `heard`: what was said, where the kept transcript had only its first words.
