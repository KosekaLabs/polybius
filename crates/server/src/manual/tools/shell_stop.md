Use it to stop a command that `shell` runs in the background: a server you started and no longer need, a watcher, a build gone wrong, a wait that will never end. Give its task id, as `shell` gave it when the command went to the background (`b` and eight letters or digits). The command is asked to end, then made to after two seconds, with everything it started (its whole process group), so nothing it left behind keeps running.

It answers whether it stopped, or that no command runs as that id (it may have ended already: you are told when one does). Stopping a command is allowed in every permission mode. Stop every server or watcher you started before your work ends: the server is shared.

Example: `{"shell_id": "b1a2b3c4d"}`.
