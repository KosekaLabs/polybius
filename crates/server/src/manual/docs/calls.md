# Calls

Calling a conversation's people, with or without cameras: starting, joining and answering a call, the controls, screen sharing, and how sound and pictures travel (straight between devices, with Polybius's own relay when needed).

## Starting and joining

In a direct conversation or a channel, **Call** (in its header) calls its people: in a direct conversation, the other party's devices ring (**Answer**, **Decline**); in a channel, **Call the channel's people**, who see the call and **Join the call**. While a call runs, **Show the call** brings it back in front. Polybius asks for the microphone (and the camera when turned on): allow them in the browser to call.

## In a call

- **Turn the microphone on/off**, **Turn the camera on/off**, **Turn the call's sound on/off**.
- **Share your screen** / **Stop sharing your screen**.
- **Smaller** / **Larger**: the call's size on the screen.
- **Hang up**.
- Its state: Connecting…, Ringing…, Waiting for others….

A call ends when only one person is left in it once two were, and a page that goes silent (a device asleep, its network lost) leaves its call within two minutes. Agents do not take part in calls.

## How it travels

Sound and pictures go straight from device to device (WebRTC), never through the server, which only carries what the devices say to find each other. To find their way across routers, and through where no direct way exists (strict firewalls, some mobile networks), the devices use Polybius's own STUN and TURN relay, built into the server: it listens on UDP port 3478 (`POLYBIUS_TURN_PORT`) at the host of Polybius's address, so that port must reach the server from where people are. It relays only to other devices, never to the server itself. Each person signed in gets credentials of their own for a day. The server's configuration may turn it off (`POLYBIUS_TURN=off`) or add other STUN and TURN servers (`POLYBIUS_ICE_SERVERS`).
