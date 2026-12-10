// On Wayland, screen capture and global shortcuts go through the desktop portals.
export const isWayland = process.platform === 'linux' && process.env.XDG_SESSION_TYPE === 'wayland'
