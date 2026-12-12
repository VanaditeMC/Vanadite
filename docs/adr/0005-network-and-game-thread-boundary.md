# ADR 0005: Async networking with channels into the game loop

- Status: accepted
- Date: 2026-12-12

## Context

Network I/O, encryption and compression should never slow down the tick. Game state must
also not be changed from network threads.

## Decision

- Every connection is a task on a Tokio runtime. Handshake, status, login, authentication
  (a blocking HTTPS call on the blocking pool) and configuration are handled entirely in
  that task.
- In the play state the connection is split:
  - The **reader** decodes packets into typed messages and sends them through a bounded
    channel (1024 messages) to the player's state. A slow game therefore slows the
    client's TCP stream instead of using unbounded memory.
  - The **writer** receives encoded payloads, then frames, compresses and encrypts them
    in batches. Each player's queued bytes are bounded (64 MiB). A client that falls
    further behind is disconnected.
- The game thread only reads from and writes to channels and never waits on sockets.
- Chunk packets are encoded inside the parallel region phase. Compression happens in the
  writer tasks, so both run on many cores.

## Consequences

- Packets a client sends are processed at the next tick, as in vanilla.
- Changes made by the game (block updates, chat) are sent within the same tick.
