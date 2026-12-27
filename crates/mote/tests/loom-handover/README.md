# Connection handover model

Run cargo t --manifest-path=crates/mote/tests/loom-handover/Cargo.toml from the repository root.
The model is a separate workspace so application builds do not compile Loom.

The model races an idle owner resuming or closing against a take. The taker
pins the socket identity before deleting the original epoll registration.
Failed deletion leaves ownership in place. The original task sees the move
marker before it can read and its descriptor number can be recycled safely.
The model abstracts kernel operations. Loopback tests cover the actual sockets.
