#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat >&2 <<'USAGE'
Usage: generate-image.sh --prompt TEXT --output PATH
                         [--provider nano-banana|gateway] [--tier draft|final]
                         [--aspect RATIO] [--size 1K|2K|4K]
                         [--reference PATH]... [--dry-run]

--aspect sets the aspect ratio (1:1, 2:3, 3:2, 3:4, 4:3, 4:5, 5:4, 9:16, 16:9,
21:9); --size sets the resolution tier. Both default to the model's own choice.

The default provider is Google Nano Banana, with the credential read from
GEMINI_API_KEY. --provider gateway sends one GPT Image 2 request through the
Home Gateway in ~/.cas/config.toml [factory.gateway] (endpoint and key_file);
there --size needs --aspect, and references must be PNG, JPEG or WebP.
Use --dry-run to validate routing without an API request.
USAGE
}

prompt=""
output=""
provider="nano-banana"
tier="draft"
aspect=""
size=""
dry_run=false
references=()

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prompt)
            [[ $# -ge 2 ]] || { echo "error: --prompt needs a value" >&2; usage; exit 2; }
            prompt="$2"
            shift 2
            ;;
        --output)
            [[ $# -ge 2 ]] || { echo "error: --output needs a value" >&2; usage; exit 2; }
            output="$2"
            shift 2
            ;;
        --provider)
            [[ $# -ge 2 ]] || { echo "error: --provider needs a value" >&2; usage; exit 2; }
            provider="$2"
            shift 2
            ;;
        --tier)
            [[ $# -ge 2 ]] || { echo "error: --tier needs a value" >&2; usage; exit 2; }
            tier="$2"
            shift 2
            ;;
        --aspect)
            [[ $# -ge 2 ]] || { echo "error: --aspect needs a value" >&2; usage; exit 2; }
            aspect="$2"
            shift 2
            ;;
        --size)
            [[ $# -ge 2 ]] || { echo "error: --size needs a value" >&2; usage; exit 2; }
            size="$2"
            shift 2
            ;;
        --reference)
            [[ $# -ge 2 ]] || { echo "error: --reference needs a value" >&2; usage; exit 2; }
            references+=("$2")
            shift 2
            ;;
        --dry-run)
            dry_run=true
            shift
            ;;
        -h|--help)
            usage >&1
            exit 0
            ;;
        *)
            echo "error: unknown argument: $1" >&2
            usage
            exit 2
            ;;
    esac
done

if [[ -z "$prompt" || -z "$output" ]]; then
    echo "error: --prompt and --output are required" >&2
    usage
    exit 2
fi

# Both providers in this helper send data to external models.
project_root="$PWD"
while [[ "$project_root" != / && ! -d "$project_root/.cas" ]]; do
    project_root="$(dirname "$project_root")"
done
project_config="${CAS_ROOT:-$project_root/.cas}/config.toml"
if [[ -f "$project_config" ]] && grep -q local_only "$project_config"; then
    local_only="$(cas config get llm.local_only)"
    if [[ "$local_only" != false ]]; then
        echo "error: llm.local_only=$local_only refused --provider $provider. Use an approved llm.local.image_mcp_servers route." >&2
        exit 2
    fi
fi

case "$tier" in
    draft|final) ;;
    *)
        echo "error: --tier must be draft or final" >&2
        exit 2
        ;;
esac

case "$provider:$tier" in
    nano-banana:draft) model="gemini-3.1-flash-image" ;;
    nano-banana:final) model="gemini-3-pro-image" ;;
    gateway:draft) model="gpt-image-2"; quality="low" ;;
    gateway:final) model="gpt-image-2"; quality="high" ;;
    *)
        echo "error: --provider must be nano-banana or gateway" >&2
        exit 2
        ;;
esac

case "$aspect" in
    ""|1:1|2:3|3:2|3:4|4:3|4:5|5:4|9:16|16:9|21:9) ;;
    *)
        echo "error: --aspect must be one of 1:1 2:3 3:2 3:4 4:3 4:5 5:4 9:16 16:9 21:9" >&2
        exit 2
        ;;
esac

case "$size" in
    ""|1K|2K|4K) ;;
    *)
        echo "error: --size must be 1K, 2K or 4K" >&2
        exit 2
        ;;
esac

# Only the machine's own config names the hub: a project config must not be able
# to redirect the client key.
gateway_setting() {
    [[ -f "$HOME/.cas/config.toml" ]] || return 0
    awk -v name="$1" '
        /^[ \t]*\[/ { inside = ($0 ~ /^[ \t]*\[factory\.gateway\][ \t]*(#.*)?$/); next }
        inside && $0 ~ "^[ \t]*" name "[ \t]*=" {
            sub(/^[^=]*=[ \t]*/, "")
            quote = substr($0, 1, 1)
            if (quote != "\"" && quote != "\047") exit
            rest = substr($0, 2)
            print substr(rest, 1, index(rest, quote) - 1)
            exit
        }
    ' "$HOME/.cas/config.toml"
}

# Same rules as Cassy's own gateway transport: a loopback or tailnet hub and a
# private one-line key file. Errors never show the address or the key.
load_gateway() {
    local host_pattern key_file
    gateway="$(gateway_setting endpoint)"
    key_file="$(gateway_setting key_file)"
    if [[ -z "$gateway" || -z "$key_file" ]]; then
        echo "error: Home Gateway is not configured; set endpoint and key_file under [factory.gateway] in ~/.cas/config.toml" >&2
        exit 2
    fi
    while [[ "$gateway" == */ ]]; do gateway="${gateway%/}"; done
    host_pattern='localhost|127(\.[0-9]{1,3}){3}|\[::1\]|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])(\.[0-9]{1,3}){2}|\[[fF][dD]7[aA]:115[cC]:[aA]1[eE]0:[0-9a-fA-F:]+\]|[A-Za-z0-9.-]+\.ts\.net'
    if [[ ! "$gateway" =~ ^https?://($host_pattern)(:[0-9]+)?(/[A-Za-z0-9._~/-]*)?$ ]]; then
        echo "error: the Home Gateway endpoint must be a plain http(s) loopback or tailnet URL" >&2
        exit 2
    fi
    case "$key_file" in "~"*) key_file="$HOME${key_file#\~}" ;; esac
    if [[ ! -f "$key_file" || ! -r "$key_file" ]]; then
        echo "error: Home Gateway key file is missing or unreadable: $key_file" >&2
        exit 2
    fi
    if [[ "$(ls -lL "$key_file" | cut -c5-10)" != "------" ]]; then
        echo "error: Home Gateway key file must be private (chmod 600): $key_file" >&2
        exit 2
    fi
    gateway_key="$(<"$key_file")"
    if [[ -z "$gateway_key" || "$gateway_key" =~ [[:space:][:cntrl:]] ]]; then
        echo "error: Home Gateway key file must hold one key on one line: $key_file" >&2
        exit 2
    fi
}

# GPT Image 2 takes WIDTHxHEIGHT: multiples of 16, no edge over 3840, at most
# 8294400 pixels. Pick the largest exact-ratio size within the tier.
gateway_dimensions() {
    local wide="${aspect%:*}" high="${aspect#*:}" budget step=1
    case "${size:-1K}" in
        1K) budget=1048576 ;;
        2K) budget=4194304 ;;
        4K) budget=8294400 ;;
    esac
    # 21:9 is 7:3; the reduced ratio gives finer steps.
    [[ "$aspect" != 21:9 ]] || { wide=7; high=3; }
    while ((256 * wide * high * (step + 1) * (step + 1) <= budget
        && 16 * wide * (step + 1) <= 3840 && 16 * high * (step + 1) <= 3840)); do
        step=$((step + 1))
    done
    printf '%dx%d' $((16 * wide * step)) $((16 * high * step))
}

if [[ "$provider" == gateway ]]; then
    if [[ -n "$size" && -z "$aspect" ]]; then
        echo "error: --size needs --aspect with --provider gateway" >&2
        exit 2
    fi
    dimensions=""
    [[ -z "$aspect" ]] || dimensions="$(gateway_dimensions)"
    load_gateway
elif [[ -z "${GEMINI_API_KEY:-}" ]]; then
    cat >&2 <<'MISSING_KEY'
error: GEMINI_API_KEY is not set; Nano Banana generation is unavailable.
Create a Google AI Studio API key and export GEMINI_API_KEY in the process
environment (or load it through your local secret manager), then retry.
The helper does not read or store keys from project files.
MISSING_KEY
    exit 2
fi

if [[ "$dry_run" == true && "$provider" == gateway ]]; then
    printf 'provider=home-gateway\nmodel=%s\ntier=%s\nquality=%s\nrequested=%s\nreferences=%d\ndry_run=true\n' \
        "$model" "$tier" "$quality" "${dimensions:-default}" "${#references[@]}"
    exit 0
fi
if [[ "$dry_run" == true ]]; then
    printf 'provider=google-nano-banana\nmodel=%s\ntier=%s\naspect=%s\nsize=%s\nreferences=%d\ndry_run=true\n' \
        "$model" "$tier" "${aspect:-default}" "${size:-default}" "${#references[@]}"
    exit 0
fi

# Bash 3.2 treats an empty array as unset under nounset.
for reference in ${references[@]+"${references[@]}"}; do
    if [[ ! -f "$reference" ]]; then
        echo "error: reference file does not exist: $reference" >&2
        exit 2
    fi
done

reference_mime_type() {
    case "$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')" in
        *.png) printf 'image/png' ;;
        *.webp) printf 'image/webp' ;;
        *.gif) printf 'image/gif' ;;
        *.jpg|*.jpeg) printf 'image/jpeg' ;;
        *)
            echo "error: unsupported reference type (use png, jpeg, webp, or gif): $1" >&2
            exit 2
            ;;
    esac
}

output_extension_for_mime() {
    case "$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')" in
        image/png) printf 'png' ;;
        image/jpeg|image/jpg) printf 'jpg' ;;
        image/webp) printf 'webp' ;;
        image/gif) printf 'gif' ;;
        *) return 1 ;;
    esac
}

extension_matches_mime() {
    case "$(printf '%s:%s' "$1" "$2" | tr '[:upper:]' '[:lower:]')" in
        image/png:png|image/jpeg:jpg|image/jpeg:jpeg|image/jpg:jpg|image/jpg:jpeg|image/webp:webp|image/gif:gif)
            return 0
            ;;
        *)
            return 1
            ;;
    esac
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

printf '%s' "$prompt" > "$work/prompt.txt"
jq -n --rawfile prompt "$work/prompt.txt" '[{text: $prompt}]' > "$work/parts.json"
reference_index=0
for reference in ${references[@]+"${references[@]}"}; do
    base64 < "$reference" | tr -d '\r\n' > "$work/reference-$reference_index.b64"
    reference_mime="$(reference_mime_type "$reference")"
    if [[ "$provider" == gateway && "$reference_mime" == image/gif ]]; then
        echo "error: GPT Image 2 references must be png, jpeg or webp: $reference" >&2
        exit 2
    fi
    jq --arg mime "$reference_mime" --rawfile data "$work/reference-$reference_index.b64" \
        '. + [{inlineData: {mimeType: $mime, data: $data}}]' \
        "$work/parts.json" > "$work/parts.next.json"
    mv "$work/parts.next.json" "$work/parts.json"
    reference_index=$((reference_index + 1))
done

curl_headers="$work/curl-headers.txt"
write_headers() {
    (
        umask 077
        printf '%s\nContent-Type: application/json\n' "$1" > "$curl_headers"
    )
    chmod 600 "$curl_headers"
}

request_gateway() {
    local route=generations status api_error magic width height
    [[ ${#references[@]} -eq 0 ]] || route=edits
    jq --arg model "$model" --arg quality "$quality" --arg size "$dimensions" '
        {model: $model, prompt: .[0].text, n: 1, quality: $quality}
        + (if $size == "" then {} else {size: $size} end)
        + (if length == 1 then {} else
            {images: [.[1:][].inlineData | {image_url: "data:\(.mimeType);base64,\(.data)"}]}
          end)
    ' "$work/parts.json" > "$work/payload.json"
    write_headers "Authorization: Bearer $gateway_key"
    # -q and --noproxy keep a curlrc or proxy from carrying the key elsewhere.
    if ! status="$(curl -q -sS --noproxy '*' --connect-timeout 15 --max-time 600 \
        -o "$work/response.json" -w '%{http_code}' \
        -H "@$curl_headers" \
        --data-binary "@$work/payload.json" "$gateway/v1/images/$route" 2>/dev/null)"; then
        echo "error: Home Gateway request failed or timed out; check that the gateway is running" >&2
        exit 1
    fi
    if [[ "$status" != 200 ]]; then
        api_error="$(jq -r '.error.message? // empty' "$work/response.json" 2>/dev/null || true)"
        api_error="${api_error//"$gateway_key"/[redacted]}"
        echo "error: Home Gateway refused the image request (HTTP $status)${api_error:+: $api_error}" >&2
        exit 1
    fi
    if ! jq -er '.data[0].b64_json' "$work/response.json" 2>/dev/null | base64 -d > "$work/image" 2>/dev/null; then
        echo "error: Home Gateway response contained no image data" >&2
        exit 1
    fi
    magic="$(head -c 24 "$work/image" | od -An -v -tx1 | tr -d ' \n')"
    if [[ ! "$magic" =~ ^89504e470d0a1a0a0000000d49484452([0-9a-f]{8})([0-9a-f]{8})$ ]]; then
        echo "error: Home Gateway response was not a PNG image" >&2
        exit 1
    fi
    width=$((16#${BASH_REMATCH[1]}))
    height=$((16#${BASH_REMATCH[2]}))
    returned_mime="image/png"
    actual_dimensions="${width}x${height}"
    if [[ -n "$dimensions" && "$actual_dimensions" != "$dimensions" ]]; then
        echo "warning: requested $dimensions but the gateway returned $actual_dimensions; crop or regenerate before use" >&2
    fi
}

request_nano_banana() {
    local endpoint image_data api_error
    jq --arg aspect "$aspect" --arg size "$size" '
        {contents: [{parts: .}]}
        + if $aspect == "" and $size == "" then {} else
            {generationConfig: {
                responseModalities: ["IMAGE"],
                imageConfig: (
                    (if $aspect == "" then {} else {aspectRatio: $aspect} end)
                    + (if $size == "" then {} else {imageSize: $size} end)
                )
            }}
          end
    ' "$work/parts.json" > "$work/payload.json"
    endpoint="https://generativelanguage.googleapis.com/v1beta/models/${model}:generateContent"
    write_headers "x-goog-api-key: $GEMINI_API_KEY"
    if ! curl -sS --connect-timeout 15 --max-time 180 \
        -H "@$curl_headers" \
        --data-binary "@$work/payload.json" "$endpoint" > "$work/response.json"; then
        echo "error: Nano Banana request failed; check network access and Google AI Studio credentials" >&2
        exit 1
    fi

    image_data="$(jq -r '
        first(.candidates[]?.content.parts[]? | (.inlineData // .inline_data) | .data) // empty
    ' "$work/response.json")"
    if [[ -z "$image_data" ]]; then
        api_error="$(jq -r '.error.message // empty' "$work/response.json" 2>/dev/null || true)"
        if [[ -n "$api_error" ]]; then
            echo "error: Nano Banana returned an API error: $api_error" >&2
        else
            echo "error: Nano Banana response contained no image data" >&2
        fi
        exit 1
    fi

    returned_mime="$(jq -r '
        first(.candidates[]?.content.parts[]? | (.inlineData // .inline_data) |
            (.mimeType // .mime_type)) // empty
    ' "$work/response.json")"
    printf '%s' "$image_data" | base64 -d > "$work/image"
}

if [[ "$provider" == gateway ]]; then
    request_gateway
else
    request_nano_banana
fi

final_output="$output"
if [[ -n "$returned_mime" ]]; then
    returned_mime="${returned_mime%%;*}"
    if actual_extension="$(output_extension_for_mime "$returned_mime")"; then
        output_name="$(basename "$output")"
        requested_extension=""
        if [[ "$output_name" == *.* ]]; then
            requested_extension="${output_name##*.}"
        fi
        if ! extension_matches_mime "$returned_mime" "$requested_extension"; then
            output_stem="${output_name%.*}"
            if [[ "$output_name" != *.* ]]; then
                output_stem="$output_name"
            fi
            output_dir="$(dirname "$output")"
            if [[ "$output_dir" == "." ]]; then
                final_output="$output_stem.$actual_extension"
            else
                final_output="$output_dir/$output_stem.$actual_extension"
            fi
            echo "warning: MIME mismatch: API returned $returned_mime but requested output '$output'; writing '$final_output'" >&2
        fi
    else
        echo "warning: API returned unsupported image MIME '$returned_mime'; writing requested output '$output'" >&2
    fi
else
    echo "warning: API response omitted image MIME type; writing requested output '$output'" >&2
fi

mkdir -p "$(dirname "$final_output")"
cp "$work/image" "$final_output"
printf 'wrote=%s\nmodel=%s\n' "$final_output" "$model"
if [[ "$provider" == gateway ]]; then
    printf 'requested=%s\ndimensions=%s\n' "${dimensions:-default}" "$actual_dimensions"
fi
