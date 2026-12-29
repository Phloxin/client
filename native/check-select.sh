#!/usr/bin/env bash
# Shared change-detection helper sourced by native/check.sh and native/check-windows.sh.
#
# Caller must set:
#   MODE  ("quick" or "full")
#   BASE  (git commit ref, e.g. "HEAD")
#   ROOT  (git worktree root; caller must already be cd'd into $ROOT)
#
# Outputs:
#   SEL_VOICE SEL_ENGINE SEL_CORE SEL_CLIENT SEL_ACTIVITIES SEL_JS SEL_FMT SEL_FMT_CLIENT
#   SEL_FMT_ACTIVITIES SEL_WEB SEL_FMT_WEB (each 0 or 1)

changed_files() {
  git diff --name-only "$BASE" --
  git status --porcelain | sed -e 's/^...//' -e 's/.* -> //' -e 's/^"//' -e 's/"$//'
}

SEL_VOICE=0 SEL_ENGINE=0 SEL_CORE=0 SEL_CLIENT=0 SEL_ACTIVITIES=0 SEL_JS=0 SEL_FMT=0 SEL_FMT_CLIENT=0 SEL_FMT_ACTIVITIES=0 SEL_WEB=0 SEL_FMT_WEB=0
select_all() { SEL_VOICE=1 SEL_ENGINE=1 SEL_CORE=1 SEL_CLIENT=1 SEL_ACTIVITIES=1 SEL_JS=1 SEL_FMT=1 SEL_FMT_CLIENT=1 SEL_FMT_ACTIVITIES=1 SEL_WEB=1 SEL_FMT_WEB=1; }

if [ "$MODE" = full ]; then
  select_all
else
  if ! git rev-parse --verify --quiet "$BASE^{commit}" > /dev/null; then
    echo "base $BASE is not a commit" >&2
    return 2 2>/dev/null || exit 2
  fi
  CHANGED=$(changed_files | sort -u)
  hit() { printf '%s\n' "$CHANGED" | grep -Eq "^($1)(/|$)"; }
  hit 'native/audio-capture-core' && SEL_CORE=1 SEL_ENGINE=1 SEL_VOICE=1 SEL_CLIENT=1
  hit 'native/media-engine|pylon-e2ee' && SEL_ENGINE=1 SEL_VOICE=1 SEL_CLIENT=1
  hit 'native/voice|src/renderer/src/assets/soundpacks/tts' && SEL_VOICE=1 SEL_CLIENT=1
  hit 'native/voice/pylon-voice-(audio|capture|playout)' && SEL_ENGINE=1
  hit 'native/activities' && SEL_ACTIVITIES=1 SEL_VOICE=1 SEL_CLIENT=1 SEL_FMT_ACTIVITIES=1
  hit 'native/voice/pylon-voice-signal' && SEL_ACTIVITIES=1
  hit 'src/renderer/src/(activities/ui|lib/activities|styles|assets/soundpacks/default)' && SEL_ACTIVITIES=1
  hit 'native/(audio-capture-core|media-engine|activities)|pylon-e2ee' && SEL_WEB=1
  hit 'native/voice/pylon-voice-(audio|signal)' && SEL_WEB=1
  hit 'native/web' && SEL_WEB=1 SEL_CLIENT=1 SEL_FMT_WEB=1
  hit 'native/voice' && SEL_FMT=1
  hit 'native/client|resources/tray' && SEL_CLIENT=1 SEL_FMT_CLIENT=1
  hit 'src/renderer/src/lib/(soup|e2ee)|src/renderer/src/components/nativeVoice|src/main|src/preload' && SEL_JS=1
fi
true
