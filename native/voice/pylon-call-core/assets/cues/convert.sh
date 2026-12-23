#!/usr/bin/env bash
# Makes the clips beside this file out of the Electron client's default sound pack. Run by hand
# when the sounds change, never by the build: the build reads the WAVs, which are in the
# repository. A sound may be replaced without this script: any WAV of 48 kHz, 16 bit, mono under
# the clip's name does.
#
#   nix shell nixpkgs#ffmpeg -c native/voice/pylon-call-core/assets/cues/convert.sh
#
# It needs an FFmpeg that reads MP3; the dev shell's own is built without. The clips here were made
# with FFmpeg 9.0.2. With `bitexact` and without tags the same FFmpeg makes the same bytes again.
#
# A source of one channel only changes its rate:
#
#   ffmpeg -i <source> -map 0:a:0 -map_metadata -1 -ac 1 -ar 48000 -c:a pcm_s16le \
#     -fflags +bitexact -flags:a +bitexact <clip>.wav
#
# A source of two channels becomes one as their mean, at 48 kHz, and is then given back the level
# it had. The two sides partly cancel in the mean, more in one sound than in another, which would
# leave the clips quieter than the sounds they are made of and out of balance with each other:
#
#   ffmpeg -i <source> -map 0:a:0 -map_metadata -1 \
#     -af "pan=mono|c0=0.5*c0+0.5*c1,aresample=48000,volume=<gain>dB:precision=float" \
#     -c:a pcm_s16le -fflags +bitexact -flags:a +bitexact <clip>.wav
#
# The level is the RMS over the whole file, in dBFS where a constant 1.0 is 0, as FFmpeg's
# `astats` tells it: of the source over the samples of both channels, and of the mean at 48 kHz
# over its one. The gain is the difference, to a hundredth of a dB, the same for the whole clip;
# nothing is compressed or limited. Where it would lift the highest sample past -1 dBFS it is
# lowered until it does not.
#
# It prints, for each clip, the levels, the gain and the peak in dB, and "held" where the peak
# lowered the gain.
set -euo pipefail
export LC_ALL=C

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
pack=${1:-$here/../../../../../src/renderer/src/assets/soundpacks/default}
most=-1
fold='pan=mono|c0=0.5*c0+0.5*c1,aresample=48000'

# The RMS and the peak of a file, after the filters given.
measure() {
  ffmpeg -nostdin -hide_banner -nostats -i "$1" -map 0:a:0 \
    -af "${2:+$2,}astats=measure_perchannel=none:measure_overall=RMS_level+Peak_level" \
    -f null - 2>&1 |
    awk '/RMS level dB/ { rms = $NF } /Peak level dB/ { peak = $NF } END { print rms, peak }'
}

write() {
  local clip=$1 source=$2
  shift 2
  ffmpeg -nostdin -hide_banner -loglevel error -y -i "$pack/$source" \
    -map 0:a:0 -map_metadata -1 "$@" -c:a pcm_s16le \
    -fflags +bitexact -flags:a +bitexact "$here/$clip.wav"
}

line() {
  printf '%-20s %8.2f %8.2f %8.2f %6.2f %7.2f %s\n' "$@"
}

one_channel() {
  local level peak now
  read -r level peak < <(measure "$pack/$2")
  write "$1" "$2" -ac 1 -ar 48000
  read -r now peak < <(measure "$here/$1.wav")
  line "$1" "$level" "$level" "$now" 0 "$peak" ""
}

two_channels() {
  local level folded peak gain held now
  read -r level peak < <(measure "$pack/$2")
  read -r folded peak < <(measure "$pack/$2" "$fold")
  read -r gain held < <(awk -v level="$level" -v folded="$folded" -v peak="$peak" -v most="$most" '
    BEGIN {
      gain = sprintf("%.2f", level - folded) + 0
      held = ""
      while (peak + gain > most) { gain -= 0.01; held = "held" }
      printf "%.2f %s\n", gain, held
    }')
  write "$1" "$2" -af "$fold,volume=${gain}dB:precision=float"
  read -r now peak < <(measure "$here/$1.wav")
  line "$1" "$level" "$folded" "$now" "$gain" "$peak" "$held"
}

ffmpeg -version | head -n 1
printf '%-20s %8s %8s %8s %6s %7s\n' clip source folded now gain peak

two_channels channel_switched channel_switched.mp3
two_channels taken_out you_kicked_channel.mp3
two_channels someone_joined neutral_switched_tocurrentchannel.mp3
two_channels someone_left neutral_switched_awayfromcurrentchannel.mp3
two_channels mic_muted mic_muted.mp3
two_channels mic_unmuted mic_activated.mp3
two_channels sound_muted sound_muted.mp3
two_channels sound_unmuted sound_resumed.mp3
two_channels stream_started stream_started.mp3
two_channels stream_stopped stream_stopped.mp3
one_channel incoming_call chat_message_inbound.wav
two_channels missed_call you_were_poked.mp3
one_channel talking_while_muted stop_talking.wav
two_channels gagged you_were_gagged.mp3
two_channels ungagged you_were_ungagged.mp3
two_channels connected connected.mp3
two_channels disconnected disconnected.mp3
two_channels connection_lost connection_lost.mp3
