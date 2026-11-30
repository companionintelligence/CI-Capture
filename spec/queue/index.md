# Offline Capture Queue

## Story: Durable local queue and idempotent upload

> As a user capturing local documents and audio while offline, every captured item persists safely in the local queue until acknowledged by the server, and retries never double-commit the same event.

### Queued items are acknowledged only after durable local persistence

Items move from queued to uploaded strictly after persistence and server acknowledgement.

```quint
type QueueItemState = {
  persisted: bool,
  attempts: int,
  acked: bool,
}

pure val initial: QueueItemState = {
  persisted: true,
  attempts: 0,
  acked: false,
}

pure def canUpload(q: QueueItemState): bool =
  q.persisted and not(q.acked)

pure def uploadSuccess(q: QueueItemState): QueueItemState =
  { ...q, attempts: q.attempts + 1, acked: true }

pure def alwaysAckRequiresPersistence(q: QueueItemState): bool =
  not(q.acked) or q.persisted

pure def alwaysAttemptsNonNegative(q: QueueItemState): bool =
  q.attempts >= 0

pure def sometimesAcked(q: QueueItemState): bool =
  q.acked
```
