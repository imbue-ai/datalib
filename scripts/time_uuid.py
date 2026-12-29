"""Uuids laid out as Datalib's are, for the scripts that measure a store
keyed by them. What Datalib itself mints comes from `datalib_id`
(datalib/backend/id/src/lib.rs, `time_prefixed`).
"""

import uuid


def time_prefixed(ms: int, name: str) -> str:
    """48 bits of unix milliseconds, 0 for none, then 74 of `name`'s hash."""
    b = bytearray(uuid.uuid5(uuid.NAMESPACE_URL, name).bytes)
    b[:6] = ms.to_bytes(6, "big")
    b[6] = 0x80 | (b[6] & 0x0F)
    return str(uuid.UUID(bytes=bytes(b)))
