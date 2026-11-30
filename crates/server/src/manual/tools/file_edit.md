Use it to change part of a file: `old_string` is replaced by `new_string`. `old_string` must be found in the file exactly as it is, its spaces, tabs and line ends included, and once only: give enough of the text around it to make it unique, or set `replace_all` to change it everywhere (a name renamed in a file, say). Never copy the line numbers `file_read` shows into it: they are not in the file.

The file must have been read in this session (`file_read`), and not changed since; if it changed, read it again. It answers the line the change begins at, or how many places changed. When `old_string` is not found, it says so: read the file again rather than guess. Your permission mode decides where you may change files on your own, as for `file_write`.

Example: `{"file_path": "/workspace/polybius/src/a.rs", "old_string": "fn old()", "new_string": "fn new()"}`.
