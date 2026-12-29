#!/usr/bin/env bash
# Makes the clips in the folders beside this file, `default` and `tts`, out of the Electron
# client's two sound packs. Run by hand when the sounds change, never by the build: the build reads
# the WAVs, which are in the repository. A sound may be replaced without this script: any WAV of
# 24 kHz, 16 bit, mono under the clip's name does.
#
#   nix shell nixpkgs#ffmpeg -c native/voice/pylon-call-core/assets/cues/convert.sh
#
# It needs an FFmpeg that reads MP3; the dev shell's own is built without. The clips here were made
# with FFmpeg 9.0.2. With `bitexact` and without tags the same FFmpeg makes the same bytes again.
#
# The clips are at half the rate they are played at, which halves what they add to the program.
#
# A source of one channel only changes its rate:
#
#   ffmpeg -i <source> -map 0:a:0 -map_metadata -1 -ac 1 -ar 24000 -c:a pcm_s16le \
#     -fflags +bitexact -flags:a +bitexact <clip>.wav
#
# A source of two channels becomes one as their mean, at 24 kHz, and is then given back the level
# it had. The two sides partly cancel in the mean, more in one sound than in another, which would
# leave the clips quieter than the sounds they are made of and out of balance with each other:
#
#   ffmpeg -i <source> -map 0:a:0 -map_metadata -1 \
#     -af "pan=mono|c0=0.5*c0+0.5*c1,aresample=24000,volume=<gain>dB:precision=float" \
#     -c:a pcm_s16le -fflags +bitexact -flags:a +bitexact <clip>.wav
#
# The level is the RMS over the whole file, in dBFS where a constant 1.0 is 0, as FFmpeg's
# `astats` tells it: of the source over the samples of both channels, and of the mean at 24 kHz
# over its one. The gain is the difference, to a hundredth of a dB, the same for the whole clip;
# nothing is compressed or limited. Where it would lift the highest sample past -1 dBFS it is
# lowered until it does not.
#
# It prints, for each clip, the levels, the gain and the peak in dB, and "held" where the peak
# lowered the gain; and at the end the bytes of each pack.
set -euo pipefail
export LC_ALL=C

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
packs=${1:-$here/../../../../../src/renderer/src/assets/soundpacks}
rate=24000
most=-1
fold="pan=mono|c0=0.5*c0+0.5*c1,aresample=$rate"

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
  ffmpeg -nostdin -hide_banner -loglevel error -y -i "$source" \
    -map 0:a:0 -map_metadata -1 "$@" -c:a pcm_s16le \
    -fflags +bitexact -flags:a +bitexact "$here/$clip.wav"
}

line() {
  printf '%-32s %8.2f %8.2f %8.2f %6.2f %7.2f %s\n' "$@"
}

one_channel() {
  local level peak now
  read -r level peak < <(measure "$2")
  write "$1" "$2" -ac 1 -ar "$rate"
  read -r now peak < <(measure "$here/$1.wav")
  line "$1" "$level" "$level" "$now" 0 "$peak" ""
}

two_channels() {
  local level folded peak gain held now
  read -r level peak < <(measure "$2")
  read -r folded peak < <(measure "$2" "$fold")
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

# clip <clip> <the sound's name in the packs>, in both packs. The packs hold it as MP3 or as WAV.
clip() {
  local pack source channels
  for pack in default tts; do
    source=$packs/$pack/$2.wav
    [ -e "$source" ] || source=$packs/$pack/$2.mp3
    channels=$(ffprobe -v error -select_streams a:0 -show_entries stream=channels \
      -of default=noprint_wrappers=1:nokey=1 "$source")
    case $channels in
    1) one_channel "$pack/$1" "$source" ;;
    2) two_channels "$pack/$1" "$source" ;;
    *)
      echo "$source: $channels channels" >&2
      exit 1
      ;;
    esac
  done
}

ffmpeg -version | head -n 1
mkdir -p "$here/default" "$here/tts"
printf '%-32s %8s %8s %8s %6s %7s\n' clip source folded now gain peak

clip channel_switched channel_switched
clip taken_out you_kicked_channel
clip someone_joined neutral_switched_tocurrentchannel
clip someone_left neutral_switched_awayfromcurrentchannel
clip mic_muted mic_muted
clip mic_unmuted mic_activated
clip sound_muted sound_muted
clip sound_unmuted sound_resumed
clip stream_started stream_started
clip stream_stopped stream_stopped
clip message_received chat_message_inbound
clip message_sent chat_message_outbound
clip poked you_were_poked
clip talking_while_muted stop_talking
clip gagged you_were_gagged
clip ungagged you_were_ungagged
clip connected connected
clip disconnected disconnected
clip connection_lost connection_lost
clip away_on away_activated
clip away_off away_deactivated
clip channel_created channel_created
clip channel_edited channel_edited
clip channel_deleted channel_deleted
clip your_channel_edited your_channel_was_edited
clip you_kicked_server you_kicked_server
clip you_were_banned you_were_banned
clip someone_kicked_channel neutral_kicked_channel_awayfromcurrentchannel
clip someone_kicked_server neutral_kicked_server_currentchannel
clip someone_banned neutral_banned_server_currentchannel
clip error error
clip insufficient_permissions insufficient_permissions
clip channel_moved channel_moved
clip activity_card_deal activity_card_deal
clip activity_card_slide activity_card_slide
clip activity_card_shuffle activity_card_shuffle
clip activity_card_place activity_card_place
clip you_were_moved you_were_moved
clip someone_moved_in neutral_moved_tocurrentchannel
clip someone_moved_out neutral_moved_awayfromcurrentchannel
clip someone_connection_lost neutral_connection_connectionlost_currentchannel

for pack in default tts; do
  cat "$here/$pack"/*.wav | wc -c | awk -v pack="$pack" '{ print pack ": " $1 " bytes" }'
done
