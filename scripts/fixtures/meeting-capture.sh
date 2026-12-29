#!/bin/sh
# Synthetic subprocess for capture contract tests. Never opens audio devices.
set -eu
[ "$1" = record ]
session=$2
directory=$(dirname "$session")
id=$(/usr/bin/plutil -extract id raw -o - "$session")
printf '%s\n' '{"event":"first_buffer","source":"system","start_offset_ms":0}'
reason=time_limit
if [ "${PARAKEET_FIXTURE_TIMED_CAPTURE:-0}" != 1 ]; then
    read -r command
    [ "$command" = stop ]
    reason=user_stop
fi

# Eight seconds of mono 16-bit PCM silence at 16 kHz. FFprobe detects WAV by content.
{
    printf 'RIFF\044\350\003\000WAVEfmt \020\000\000\000\001\000\001\000\200\076\000\000\000\175\000\000\002\000\020\000data\000\350\003\000'
    dd if=/dev/zero bs=32000 count=8 2>/dev/null
} > "$directory/system-raw.caf"
microphone=null
if /usr/bin/plutil -extract microphone_uid raw -expect string -o - "$session" >/dev/null 2>&1; then
    microphone='"fixture-mic"'
fi
printf '{"schema":"com.parakeet.local.capture","schemaVersion":1,"meeting":{"id":"%s","title":"Fixture","durationMs":8000}}\n' "$id" > "$directory/manifest.json"
printf '{"requestedSystemAudio":true,"requestedMicrophoneUID":%s,"stop_reason":"%s","sourceAlignment":{"system":{"startOffsetMs":0,"sampleRate":16000,"writtenFrameCount":128000,"timelineFrameCount":128000,"firstBufferReceived":true}}}\n' "$microphone" "$reason" > "$directory/meeting-recording-metadata.json"
printf '{"event":"completed","report":{"stop_reason":"%s"}}\n' "$reason"
