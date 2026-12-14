#!/usr/bin/env bash
# Fetches the speech used by the harness and converts it to 48 kHz mono 16-bit WAV
# in data/speech. Sources (Wikimedia Commons, Spoken Wikipedia):
#   far_moreau            "Spoken Wikipedia en All I Want for Christmas (film)", Nicholas Moreau, CC BY-SA 4.0
#   near_secretbroker     "En-Nabia-article", Secret Broker, CC BY-SA 4.0
#   babble_erock          "Simple en Stop-motion", Erock23432, CC0
#   babble_rancid         "En-Antidisestablishmentarianism-article", Reason turns rancid, CC BY-SA 3.0
#   babble_yottie         "Simple en Yotcmdr Simple News article 5", Yottie, CC BY-SA 3.0
#   babble_apostateabe    "En-WikiProject Spoken Wikipedia Article choice guidelines-article", ApostateAbe, CC BY-SA 3.0
#   near_tts              the client's own TTS clips (src/renderer/src/assets/soundpacks/tts), concatenated
# Needs curl and ffmpeg (nix shell nixpkgs#ffmpeg).
set -euo pipefail
cd "$(dirname "$0")/.."
TTS="${PYLON_TTS_DIR:-$(cd ../../.. && pwd)/src/renderer/src/assets/soundpacks/tts}"
mkdir -p data/download data/speech
base=https://upload.wikimedia.org/wikipedia/commons
get() { [ -f "data/download/$2" ] || curl -sfL -A "mic-spike/0.1" -o "data/download/$2" "$base/$1"; }
get "d/d7/Spoken_Wikipedia_en_All_I_Want_for_Christmas_%28film%29.ogg" moreau.ogg
get "4/48/En-Nabia-article.oga" secretbroker.oga
get "3/3a/Simple_en_Stop-motion.oga" erock.oga
get "4/46/En-Antidisestablishmentarianism-article.oga" rancid.oga
get "5/54/Simple_en_Yotcmdr_Simple_News_article_5.oga" yottie.oga
get "5/57/En-WikiProject_Spoken_Wikipedia_Article_choice_guidelines-article.ogg" apostateabe.ogg
ff() { ffmpeg -v error -y -ss "$3" -t "$4" -i "data/download/$1" -ac 1 -af "aresample=48000:resampler=soxr:precision=28" -ar 48000 -c:a pcm_s16le "data/speech/$2"; }
ff moreau.ogg far_moreau.wav 20 75
ff secretbroker.oga near_secretbroker.wav 3 75
ff erock.oga babble_erock.wav 0 61
ff rancid.oga babble_rancid.wav 5 75
ff yottie.oga babble_yottie.wav 0 70
ff apostateabe.ogg babble_apostateabe.wav 5 75
args=(); filt=""; cat=""; i=0
for f in $(ls "$TTS"/*.wav | sort); do
  args+=(-i "$f")
  filt+="[$i:a]aresample=48000:resampler=soxr,aformat=channel_layouts=mono,apad=pad_dur=0.35[a$i];"
  cat+="[a$i]"; i=$((i+1))
done
ffmpeg -v error -y "${args[@]}" -filter_complex "${filt}${cat}concat=n=$i:v=0:a=1[out]" -map "[out]" -ar 48000 -c:a pcm_s16le data/speech/near_tts.wav
ls -l data/speech
