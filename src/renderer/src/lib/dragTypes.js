// Client entries carry their id under a custom MIME type so a channel only reacts
// to a client drag, never the channel-reorder drag (which uses text/plain).
export const CLIENT_DND_TYPE = 'application/x-client-id'
