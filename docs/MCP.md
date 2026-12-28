# Local MCP server

Preferences → MCP enables Aurora’s Model Context Protocol server for the current viewer. It starts in the world and stops on logout, exit or disabling the setting. The default endpoint is `http://127.0.0.1:33777/mcp`. Choose a different port for each viewer if running several. The page displays the address once listening. A failed bind is retried every five seconds.

**Enable this only on a trusted machine.** The server accepts connections from local programs without a password. Every local program can act through the logged-in account, including reading private conversations, taking screenshots, sending messages, giving items away, moving inventory to Trash, editing scripts and interacting with objects. Do not forward the port, expose it through a proxy or give untrusted content control of a client. Tool output from residents, scripts and objects is untrusted input.

## Additional permissions

Each permission starts off. These settings persist across logins. Disable MCP when finished.

- **Bridge chat** allows scripted channel sends and listeners through Aurora's own bridge, on any channel, negative ones included. The bridge must be enabled and worn. Up to four channels can be open at once, for 30 seconds by default and an hour at most (`seconds`). The viewer keeps the lines until `chat.replies` reads them, up to 100 per channel, and for an hour after the listen ends. A teleport or a script reset interrupts a listen: the viewer reopens it, and `chat.replies` returns `interrupted` when lines may be missing and `dropped` when the buffer was full. A relog closes every listen, and `chat.replies` then returns an error. `chat.stopListen` closes a channel at once and discards its unread lines. Channel 2525 cannot be opened: the bridge uses it itself. Under `@recvchat` or `@recvemote` only channel 0 is refused; the other channels stay open. Under `@shownearby` the negative channels stay open, without what other residents say there. Under `@shownames` or `@showloc` the negative channels stay open for what your own objects say, worn or rezzed near you, with the names and places masked as in nearby chat; other speakers' lines are left out without a notice. Under any of these three restrictions channel 0 is refused, and a positive channel returns only what you type on it yourself, such as `/4621 Yes`. `chat.ownerSay` speaks to the user alone: the bridge says the text with `llOwnerSay` under a name of the client's choice (Iris by default), and the call reports whether the viewer showed it. For normal avatar chat, use `chat.send` with `as_avatar: true` and a channel. No bridge is needed for nearby chat history.
- **Asset uploads** allows clients to read local asset files for upload and submit chargeable requests. Use absolute local paths. Review the quote before confirming an upload. Upload fees are independent of the payment limit.
- **Permanent inventory deletion** enables `inventory.delete` with both `confirm` and `purge` true, including outside Trash. This cannot be undone. Moving an item to Trash still requires `confirm`.
- **Payments** allows `money.pay` to spend the account balance. The default maximum is L$1,000 **per payment**. There is no cumulative limit. Use `dry_run: true` for a preview. A sent payment is a request to the simulator. Check transaction history before retrying an uncertain result.

## Client setup

Select Streamable HTTP and enter the endpoint above. Aurora accepts JSON-RPC 2.0 POST requests with application/json. It offers protocol version 2025-06-18. Short requests return JSON. A longer call may return a server-sent event with the response. No separate executable is required.

To check the endpoint without changing the world, run this after enabling it and logging in yourself.

```sh
curl --no-buffer -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  --data '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ping","arguments":{}}}' \
  http://127.0.0.1:33777/mcp
```

Use `tools/list` for the [tool catalogue and input schemas](../crates/aurora-viewer/src/app/mcp/tools.json). The desktop server offers 125 tools. Firestorm registers `viewer.quit` and `headless.getSession` only in its separate headless runner. They are excluded here. There is no remote login tool.

Start with `viewer.getGrid`, `rlv.getStatus` and `rlv.canDo`. The last checks restrictions for a proposed tool and arguments. Other permission checks and simulator decisions still apply. A restriction can change while a call is pending. A blocked call returns error -32011 with restriction details. Some operations depend on visible geometry, loaded inventory, region capabilities or an attached bridge. A timeout or disconnect cannot reverse requests already sent.

`@showloc` hides your location from you, not from the agent. This is a deliberate exception of Aurora: `agent.getLocation`, `agent.isAtPlace`, `camera.set`, `camera.get`, `object.get`, `objects.getNearby`, `movement.teleport` and `movement.walkTo` give positions as usual while the viewer keeps hiding them. It applies to every client. The descriptions of these tools, and of `vision.snapshot`, ask the agent not to tell you where you are, and while `@showloc` is active each of their results repeats it in a `note`. The viewer cannot enforce that: you can still read the location wherever the client shows the results. The viewer hides the names of your region, the regions around it and your parcel in what `viewer.notify` and `chat.ownerSay` show you, map links included, but not coordinates. The tools about other people, places and nearby sounds are still refused: `avatars.getNearby`, `chat.history`, `profile.getPicks`, `profile.getClassifieds`, `search.places` and the other place searches, and `sounds.recent`. `object.get` and `objects.getNearby` are still refused under `@shownames`, `@shownearby` and `@interact`. Camera locks, visibility masks and other privacy restrictions still apply.

The agent's own camera (`camera.set` without `agent: true`, then `vision.snapshot` with `camera: "agent"`) is a deliberate, narrow exception to RLVa's rules on your view. It ignores the limits on your camera's distance and zoom, and what dims or covers your view (`@setsphere`, `@setoverlay`). `@camavdist` does not refuse it either, but the avatars it shows you as grey silhouettes are silhouettes in the agent's pictures too. In mouselook, its pictures show your whole avatar. Your own camera and view stay restricted, and so do `camera.set` with `agent: true` and snapshots of your view. While your view is restricted, the agent's pictures cannot be saved with `to_file`, but they can still be opened wherever the client shows them. The other camera rules, such as `@setcam`, `@setcam_unlock`, `@camtextures` and `@showself`, still refuse the agent's camera, as does `@shownames`. To aim without knowing the location, `camera.set` takes `offset`, in metres east, north and up from the avatar.

`agent.isAtPlace` takes a region name, a region-local position and a radius of up to 64 metres, and answers `{"at_place": true}` or `{"at_place": false}`. During a teleport the call returns an error instead of `false`.

`object.setFaces` can edit your own modifiable attachments and HUDs. RLVa edit restrictions and the Build panel’s worn texture and material permissions still apply, including when specifying an asset UUID.

## Inventory UUIDs and script resets

`inventory.search`, `inventory.getFolder`, `inventory.getItem` and `appearance.getWorn` return the inventory entry UUID as both `item_id` and `id`. Use this UUID for inventory operations. The separate `asset_id` is null unless the normal inventory **Copy Asset UUID** action permits disclosure without admin privileges. Links returned by inventory tools have a `linked_id` pointing to an item or folder. Inspect that entry for its own permissions.

For a script inside a rezzed object, use `object.contents` on the relevant prim. Pass the script's **object inventory** item UUID to `object.resetScripts`, for example `{"object_id":"<root UUID>","link":2,"item_id":"<script item UUID>"}`. A copy in personal inventory has a different UUID. The optional `script` selector accepts a unique name or item UUID instead of `item_id`.

Omitting both selectors resets every modifiable script on the chosen link, or across the linkset if you also omit `link`. This clears script state. Missing, ambiguous and entirely protected selections fail. A mixed selection reports protected scripts in `skipped`. The `reset` count records requests submitted. The simulator does not acknowledge resets, and a later `running` status cannot prove a reset completed.

## Textures and buffers in other folders

`upload.material` and `upload.mesh` read the textures and buffers a `.gltf` or `.dae` file names. By default these must sit in the file's own folder or below it. For a project that keeps them elsewhere, for example `materials/suit.gltf` with `../textures/suit.png`, pass `root`, the absolute path of a directory that holds both:

```json
{"path": "/projects/suit/materials/suit.gltf", "root": "/projects/suit"}
```

With `root`, the file being uploaded must be inside that directory, and so must every LOD and physics file. Choose the smallest directory that works, because a model file can name any texture inside it. A path that leaves `root` is refused, even if it comes back in. Symbolic links, absolute paths, URLs, network paths, other file types and files over 256 MiB are always refused.

An error names the file, the resource and the reason, for example `suit.gltf: "../textures/suit.png" was not found`. A mesh is refused for a texture it cannot load only with `textures: true`. Otherwise its textures are not uploaded, and they do not block it.

## Mesh upload results

A dry run requests the fee and discards the offer without paying. A confirmed call requests its own offer. The manual importer and MCP keep their offers separate.

A failed confirmation sets `isError` and includes a per-file reason. For `outcome: unknown` or `uploaded_unverified`, check inventory and balance before retrying. The `uncertain` count is included in `failed`. In those cases `total_cost` is null and `confirmed_cost` covers only acknowledged receipts. If the quote changed or expired, obtain a fresh quote before confirming again.

## Object placement

`object.create` and `object.rez` place directly at the requested region coordinates. The viewer forwards recognized placement failures as MCP tool results with `isError: true`, readable text and structured details. Code `-32005` indicates a simulator placement alert. Code `-32001` indicates that Aurora could not confirm the result. Inspect nearby objects and inventory before retrying, especially with no-copy items.

The simulator does not include a request ID in these alerts. Aurora associates matching failures with the single pending MCP placement. Avoid simultaneous manual placement while a call is pending.

## Verification

The offline workspace tests include a loopback transport test, preferences reset, schema validation, bridge parsing, asset permissions, path planning, snapshot encoding and upload path checks. For manual validation, verify the endpoint disappears on logout, check both interface styles, inspect a known object and try a small snapshot. Test each privileged action with its switch off first. Keep real payments, deletions and uploads out of a connectivity test.
