# Agents' server access

What an agent reaches of the server beyond its container, as each admin grants it: graphics cards, server folders, reading the server's files, programs and terminals, and who what it reads may be passed on to.

## The container

An agent works contained: its working folder (its copies of the channels, their repositories read only, their data folders), its home, the build slot, the system's programs and toolchains read only, and nothing else of the server. What it reaches beyond that is the admins' choice, for each agent, in the server's settings (Agents' server access), and applies from its next piece of work.

## Graphics cards

Off until turned on. Its container then gets the cards' devices, so CUDA, Vulkan and wgpu programs run there. The cards are shared with whatever else runs on the server: an agent follows the workspace's instructions about them, and a project may keep a lock of its own.

## Server folders

Each folder listed is in its container at its own path, read only, or read and write for the admins' requests, or for those of the people of a channel an admin picks: the agent is told for whose requests each is written, and writes there only for them. What it writes there is written for real, outside any repository. Never the server's root, its home, its hidden folders, the workspace's own folder, or anything that holds them.

## Read the server

Off until an admin turns it on. The agent gets three tools, served by Polybius as the server's user, outside the container: `server_list` (a folder's entries, names only), `server_read` (a text file, by lines, 200 KB at most) and `server_run` (a fixed list of programs that only read, run directly with no shell: processes, disks, services and their logs, network, graphics cards, containers, git). Nothing can change the server through them. Files that hold secrets are refused and secret-looking values are hidden. Each call is recorded, with whom the agent worked for, and the admins see the latest (Server reads).

## Terminals

The admins' terminals on the server (in the Server view) are never an agent's: its `terminal` tool asks, each time, naming a terminal, how many of its last lines and why, on a card only an admin can approve or deny, warning that a terminal may show secrets. Approved, it gets one read-only snapshot. With **Read terminals without asking**, an admin lets it read them at once, with no card, secret-looking values hidden.

## Who it may tell

What an agent reads of the server (its files, programs and terminals) is for an admin's requests; with **Anyone may ask it to read the server**, for anyone's. The agent checks it (`may`) before passing anything on, and never passes on a secret.
