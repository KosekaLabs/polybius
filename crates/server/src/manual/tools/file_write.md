Use it to make a file, or to write one anew whole: a new module, a note, a script to run. Give its absolute path and all it is to hold; its folders are made if they are not there. A file that exists is written over only once you read it in this session (`file_read`) and if it did not change since, so you never write over what you have not seen; to change part of a file, `file_edit` says only what changes, and keeps the rest exactly as it was.

It answers whether the file was made or written anew, and how many lines it holds. Your permission mode decides where you may write on your own: in accept edits, your working folder, your home and `/tmp`; in plan mode, nowhere until your plan is approved; elsewhere, the people are asked first, on a card in the conversation.

Example: `{"file_path": "/workspace/polybius/crates/server/src/new.rs", "content": "//! A new module.\n"}`.
