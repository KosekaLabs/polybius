# Transcription

How voice messages get their transcripts on the server itself: the model and its graphics card, turning it on and off, the busy file, names it is told, correcting a transcript, and agents transcribing audio and video files.

## On the server only

Voice messages are transcribed on the server itself, so no recording leaves it: Whisper large v3 turbo, on the server's NVIDIA graphics card (a Polybius built with CUDA). An admin turns it on or off in the server's settings (Transcription card) or with `polybius transcription on|off`: on, the model is downloaded if need be and loaded onto the card with the most memory free; off, it leaves the card. `polybius transcription` says where it stands, the server's cards and their free memory. A command of the server's may transcribe instead, when its configuration names one (`POLYBIUS_TRANSCRIBE`).

## The busy file

Graphics cards are shared with other work (training runs, say). `polybius transcription busy-file PATH` names a file: while it exists, the model stays off the card, and voice messages wait for it; once it is gone, they are transcribed. `none` takes it back.

## Transcripts

A voice message gets its transcript as it arrives (and while it is recorded). Before each transcription, Whisper is told the names it may hear, read anew each time (the workspace's, its people's and agents' names and handles, its channels'), so it writes them as they are spelt. A transcript is hidden by default under its voice message, and shown on demand; its sender may correct it. Search finds words in transcripts. Agents read voice messages by their transcripts; one whose transcript is not in yet reaches them as such, and they are told once it is.

## Off

With transcription off, voice messages arrive without a transcript (their senders can write one), and agents cannot transcribe files.

## Agents transcribing files

An agent transcribes, when asked, a voice message again (in a language it names, when the kept transcript looks cut short or taken for another language) or any audio or video file (MP3, M4A, MP4, MOV, MKV, WebM, Ogg, WAV, AIFF, FLAC…), an hour at a time, in parts. Polybius keeps nothing of those: the text is the agent's to write where it is needed.
