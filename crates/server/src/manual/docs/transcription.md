# Transcription

How voice messages get their transcripts on the server itself: the model, turning it on and off, the busy file, hints of words to expect, correcting a transcript, and agents transcribing audio and video files.

## On the server only

Voice messages are transcribed on the server itself, so no recording leaves it: Parakeet Redux (Parakeet TDT 0.6B v3 with ternary weights, open weights under CC BY 4.0), run by Polybius's own code on the server's processor, two of its cores at the lowest priority; no graphics card is needed. It hears some twenty-five European languages (English, French, German, Spanish, Dutch, Italian, Portuguese, Polish and others), and finds the one spoken by itself. An admin turns it on or off in the server's settings (Transcription card) or with `polybius transcription on|off`: on, the model's files (about 180 MB) are downloaded if need be and the model is loaded in a process of its own, which keeps it; off, that process ends. `polybius transcription` says where it stands. A command of the server's may transcribe instead, when its configuration names one (`POLYBIUS_TRANSCRIBE`).

## Hints

An admin keeps hints in the server's settings (Transcription card): one a line, a word or phrase to expect that the model would otherwise hear as something else: a name, a product, jargon, a number as it should be written (`100 000`). The model takes no prompt, so they act as it decodes: whenever it weighs a word that spells on a hint, whatever its case, that word is made a little likelier. A hint tips only a close call, where the model hears it nearly as well as what it would have written; what it hears clearly as something else stays as it is, however much of a long hint came before. A hint counts only as whole words, and never cuts one the model hears: a word begun for a hint stays only if the model hears it to its end, and a hint's word ended where the model goes on with a longer one gives way to it (`Sam` never makes `samedi` `Sam edi`, nor `50` makes `500` `50 0`); otherwise what it heard is written instead. One holding a character the model never writes is refused. They apply to every transcript the model makes (voice messages, files, agents' transcriptions), not to what a server command prints. 200 at most, of 100 characters each; a few dozen leave transcription about as fast (43 of them, measured: under 1 % longer in all).

## Corrections

An admin keeps corrections in the server's settings (Transcription card): one a line, what the model writes wrongly, then `=>` and what it should be, a name it does not know say. They are applied to every transcript before it is kept (voice messages, files, agents' transcriptions, and what a server command prints); a voice message transcribed while it was recorded gets them once its parts are joined, so a correction may span two parts: whole words in a row, whatever their case, the punctuation around them kept.

## The busy file

The processor is shared with other work (a training that times itself, say). `polybius transcription busy-file PATH` names a file: while it exists, the model is not loaded, and voice messages wait for it; once it is gone, they are transcribed. `none` takes it back.

## Transcripts

A voice message gets its transcript as it arrives (and while it is recorded). Its loudness is levelled first, so a quiet voice (the far side of a phone call, someone away from the microphone) is heard as well as a near one. A long recording is cut where no one speaks, into pieces of 25 seconds at most, each heard whole. A transcript is written in timed blocks: its speech and its pauses with their times, a line each (`[0:12–0:31] what was said`, and `[0:31–0:36] …` for a pause of two seconds or more), a long stretch of speech cut at the end of a sentence. The quiet before the first word and after the last is a pause too when it lasts as long (`[0:00–0:04] …`, `[5:41–6:02] …`), so the blocks span the whole recording and show any gap where speech may have been missed; a voice message heard as one block, with no pause at all, keeps its text alone, and one where nothing was heard has no transcript. A transcript is hidden by default under its voice message, and shown on demand, its times faint; its sender may correct it. Search finds words in transcripts. Agents read voice messages by their transcripts; one whose transcript is not in yet reaches them as such, and they are told once it is.

## Off

With transcription off, voice messages arrive without a transcript (their senders can write one), and agents cannot transcribe files.

## Agents transcribing files

An agent transcribes, when asked, a voice message again (when the kept transcript looks wrong or cut short) or any audio or video file (MP3, M4A, MP4, MOV, MKV, WebM, Ogg, WAV, AIFF, FLAC…): a message's, one in its own folders, or one in a channel's data folder, read only ones included, in parts that each end at a whole sentence, written in the same timed blocks (the quiet at the edges of what was heard included; a stretch with no speech at all comes back empty); a call answers within a few minutes with what was heard by then and where to go on from, so a long file takes several calls that join with no word lost or repeated, and a call cut or cancelled stops its transcription at once; a text far too short for the speech heard in it comes with a warning. Polybius keeps nothing of those: the text is the agent's to write where it is needed.
