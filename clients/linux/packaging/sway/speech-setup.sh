#!/bin/sh
# Fork (MYS-409): piper and two voices for spoken replies (freefall-linux --speak),
# downloaded to ~/.local/share/freefall/speech and each checked against its SHA-256.
# Run again with --en or --fr to change a voice; downloaded voices stay cached.
#   speech-setup.sh [--en VOICE] [--fr VOICE]
set -eu
DIR="$HOME/.local/share/freefall/speech"
EN=en_US-ryan-medium
FR=fr_FR-tom-medium
while [ $# -gt 0 ]; do
  case $1 in
    --en) EN=$2; shift 2 ;;
    --fr) FR=$2; shift 2 ;;
    *) echo "usage: $0 [--en VOICE] [--fr VOICE]" >&2; exit 2 ;;
  esac
done
[ "$(uname -m)" = x86_64 ] || { echo "piper's release here is for x86_64 only" >&2; exit 1; }

PIPER_URL=https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_linux_x86_64.tar.gz
PIPER_SHA=a50cb45f355b7af1f6d758c1b360717877ba0a398cc8cbe6d2a7a3a26e225992
VOICES_URL=https://huggingface.co/rhasspy/piper-voices/resolve/v1.0.0

# voice, SHA-256 of its .onnx, SHA-256 of its .onnx.json (samples: huggingface.co/rhasspy/piper-voices)
VOICES='
en_US-ryan-medium abf4c274862564ed647ba0d2c47f8ee7c9b717d27bdad9219100eb310db4047a 44034c056cb15681b2ad494307c7f3f2e4499d1253c700c711fa0a4607ffe78d
en_US-joe-medium 58afce0321b8d9c46d7cdf9c16500cc55a793b4220212dba6b70fb788b3baf06 3d6d5410b3795cb1950595247ef8f06190719e6fdbfa3a2356d8ec368e1aad33
en_US-john-medium 789c6c875726e627ddee93d51d8727859abe9c091c3d141591f4b83c2072e988 af60f177b6b550f3d7a302720c0fb89e7f94a82b5dca464775ef63b1c69ba09a
en_US-norman-medium b9739443232a80a59c7d18810dd856899bf16a7964725f5ab81ea49b1351cb71 6c2db7f558a4a8deb9fe822583c1c5105f6c4e834dd0f9de8ad17a888ee9fe1d
en_US-hfc_male-medium d11e403a02bdf5a670c877b3dc56e0e1c8cece6fb30289586314dffdc0a78cb0 f66847424aed0bf99ecbb5d7cfde47c0a906f426a0daf7c46f305e7d21afd886
en_US-bryce-medium dc9caa6c313199ffb5ac698b6e542fa6cba388aeaf2731e25262e33b9810aef1 7ceb1bc4af6d4e41b6d1edbb86c67e91e01eaa71f66db4cd0ae92ac704d415be
en_US-lessac-medium 5efe09e69902187827af646e1a6e9d269dee769f9877d17b16b1b46eeaaf019f efe19c417bed055f2d69908248c6ba650fa135bc868b0e6abb3da181dab690a0
en_US-amy-medium b3a6e47b57b8c7fbe6a0ce2518161a50f59a9cdd8a50835c02cb02bdd6206c18 95a23eb4d42909d38df73bb9ac7f45f597dbfcde2d1bf9526fdeaf5466977d77
en_GB-alba-medium 401369c4a81d09fdd86c32c5c864440811dbdcc66466cde2d64f7133a66ad03b aa965a2f02ecced632c2694e1fc72bbff6d65f265fab567ca945918c73dd89f4
fr_FR-tom-medium bf65074ccdeeeeaa832e75edb1c0a513c01c9a972bdf085ff8a6e71ea234fd41 2f7f885ad5a0aad802e3cc24e4f57239febdcb142b4876de5d238094674361cc
fr_FR-gilles-low 5cd711846720e261c2a176f6924c198a7424d0a75dd4b0a5357a5fb9cb739285 5a47cc0789e91267d17666bbec842dd92950669271a09023eb6970ee364cf88a
fr_FR-siwis-medium 641d1ab097da2b81128c076810edb052b385decc8be3381814802a64a73baf99 39479916c2db192b5ac9764daddd0c744d83e023ad890c6976c0633ae4df8959
fr_FR-upmc-medium 9abb3800c199148897a9ed64e100d224f3de83579f100044174ad19418f1786f e8636ec15dfd5d72db37a02cb5320a20f2b8d339f2a0e4337da64c58a33a5868
'

# fetch URL SHA256 FILE: download unless FILE is there with that checksum.
fetch() {
  if [ -f "$3" ] && echo "$2  $3" | sha256sum -c --status; then return; fi
  curl -fsSL --retry 3 -o "$3.part" "$1"
  if ! echo "$2  $3.part" | sha256sum -c --status; then
    rm -f "$3.part"
    echo "checksum mismatch: $1" >&2
    exit 1
  fi
  mv "$3.part" "$3"
}

mkdir -p "$DIR/voices"
if [ ! -x "$DIR/piper/piper" ]; then
  fetch "$PIPER_URL" "$PIPER_SHA" "$DIR/piper.tar.gz"
  tar -xzf "$DIR/piper.tar.gz" -C "$DIR"
  rm -f "$DIR/piper.tar.gz"
fi

# voice LANG NAME: fetch NAME and make it the voice for LANG (en.onnx or fr.onnx).
voice() {
  row=$(echo "$VOICES" | grep "^$2 ") || { echo "unknown voice $2; known:$(echo "$VOICES" | cut -d' ' -f1 | tr '\n' ' ')" >&2; exit 2; }
  locale=${2%%-*}
  speaker=${2#*-}
  path="${locale%%_*}/$locale/${speaker%-*}/${2##*-}/$2"
  fetch "$VOICES_URL/$path.onnx" "$(echo "$row" | cut -d' ' -f2)" "$DIR/voices/$2.onnx"
  fetch "$VOICES_URL/$path.onnx.json" "$(echo "$row" | cut -d' ' -f3)" "$DIR/voices/$2.onnx.json"
  ln -sf "voices/$2.onnx" "$DIR/$1.onnx"
  ln -sf "voices/$2.onnx.json" "$DIR/$1.onnx.json"
  echo "$1: $2"
}
voice en "$EN"
voice fr "$FR"
echo "spoken replies ready in $DIR: add --speak to freefall-linux --listen"
