import assert from 'node:assert/strict'
import test from 'node:test'
import { isDesktopEnvironment, showMinMaxButtons } from './desktopSession.js'

test('Windows and macOS count as desktop environments', () => {
  assert.equal(isDesktopEnvironment({}, 'win32'), true)
  assert.equal(isDesktopEnvironment({ XDG_CURRENT_DESKTOP: 'sway' }, 'darwin'), true)
})

test('Ubuntu GNOME is a desktop environment', () => {
  assert.equal(isDesktopEnvironment({ XDG_CURRENT_DESKTOP: 'ubuntu:GNOME' }, 'linux'), true)
})

test('KDE is a desktop environment', () => {
  assert.equal(isDesktopEnvironment({ XDG_CURRENT_DESKTOP: 'KDE' }, 'linux'), true)
})

test('Cinnamon is a desktop environment', () => {
  assert.equal(isDesktopEnvironment({ XDG_CURRENT_DESKTOP: 'X-Cinnamon' }, 'linux'), true)
})

test('sway is a window manager', () => {
  assert.equal(isDesktopEnvironment({ XDG_CURRENT_DESKTOP: 'sway' }, 'linux'), false)
})

test('Hyprland is a window manager', () => {
  assert.equal(isDesktopEnvironment({ XDG_CURRENT_DESKTOP: 'Hyprland' }, 'linux'), false)
})

test('niri is a window manager', () => {
  assert.equal(isDesktopEnvironment({ XDG_CURRENT_DESKTOP: 'niri' }, 'linux'), false)
})

test('i3 is a window manager', () => {
  assert.equal(isDesktopEnvironment({ XDG_CURRENT_DESKTOP: 'i3' }, 'linux'), false)
})

test('DESKTOP_SESSION decides when XDG_CURRENT_DESKTOP is empty', () => {
  assert.equal(
    isDesktopEnvironment({ XDG_CURRENT_DESKTOP: '', DESKTOP_SESSION: 'plasmawayland' }, 'linux'),
    true
  )
})

test('nothing set means a window manager', () => {
  assert.equal(
    isDesktopEnvironment({ XDG_CURRENT_DESKTOP: '', DESKTOP_SESSION: '' }, 'linux'),
    false
  )
  assert.equal(isDesktopEnvironment({}, 'linux'), false)
})

test('PYLON_WINDOW_BUTTONS overrides detection on Linux', () => {
  assert.equal(
    showMinMaxButtons({ XDG_CURRENT_DESKTOP: 'Hyprland', PYLON_WINDOW_BUTTONS: 'show' }, 'linux'),
    true
  )
  assert.equal(
    showMinMaxButtons({ XDG_CURRENT_DESKTOP: 'GNOME', PYLON_WINDOW_BUTTONS: 'hide' }, 'linux'),
    false
  )
})

test('without an override Linux follows detection', () => {
  assert.equal(showMinMaxButtons({ XDG_CURRENT_DESKTOP: 'Hyprland' }, 'linux'), false)
  assert.equal(
    showMinMaxButtons({ XDG_CURRENT_DESKTOP: 'KDE', PYLON_WINDOW_BUTTONS: 'auto' }, 'linux'),
    true
  )
})

test('Windows and macOS always show minimize and maximize', () => {
  assert.equal(showMinMaxButtons({ PYLON_WINDOW_BUTTONS: 'hide' }, 'win32'), true)
  assert.equal(showMinMaxButtons({ PYLON_WINDOW_BUTTONS: 'hide' }, 'darwin'), true)
})
