# Golden recordings: script

These are the clips you record of your own voice. utter's golden test compares what it
writes with the **Text** of each clip.

The recordings stay on your Mac in `~/Library/Application Support/utter/golden/`. They
never go into this repo.

## How to record

1. Record each clip in Voice Memos or QuickTime Player (File → New Audio Recording),
   with the microphone you normally use.
2. Read the **Text** as written, following the **How** note. Small slips are fine: if
   you say something different, edit the text afterwards (see below).
3. Add the recording:

   ```
   just golden-add <name> <file>
   ```

   For example: `just golden-add numbers-phone ~/Downloads/New\ Recording.m4a`. It
   converts the audio, checks the recording's length and level, and saves it with the
   clip's text. You can delete the original file afterwards.
4. If you said something different from the Text, correct `<name>.txt` in the folder
   above so that it holds exactly what you said.

Say spoken symbols as words: "slash", "comma", "dot". The text writes them as words too.
utter is measured on hearing them right. Turning them into `/` and `,` is a separate
feature, not built yet.

## Clips

### plain-intro
How: your normal pace, quiet room.
Text: Hi, this is a normal test of utter. I am speaking at my usual pace in a quiet room, the way I would dictate a message.

### numbers-phone
How: say each digit separately, as written.
Text: Call me back on four one five, five five five, zero one nine two, any time after six.

### numbers-money
How: as written.
Text: The invoice was twelve hundred and forty nine dollars and fifty cents, and it is due on the third of March.

### numbers-time-date
How: as written.
Text: The meeting moved from four fifteen to half past five on Thursday the twenty first of July, twenty twenty four.

### numbers-counts
How: as written.
Text: Scale the deployment from three replicas to twelve, and keep the memory limit at five hundred and twelve megabytes.

### path-slash
How: say "slash" and "dot" as words.
Text: Open slash etc slash hosts and add a line for the proxmox node.

### path-home
How: say "tilde", "slash" and "dot" as words.
Text: The settings file is tilde slash dot utter slash config dot toml.

### comma-words
How: say "comma" and "full stop" as words.
Text: Buy milk comma eggs comma bread and coffee full stop then call home full stop
Note: the measure of spoken punctuation.

### k8s-mesh
How: say k8s the way you normally do ("k eight s" or "kates").
Text: Our k8s cluster uses istio for the service mesh and argocd for deployments.
Hints: k8s, istio, argocd

### k8s-kubectl
How: say kubectl the way you normally do.
Text: Run kubectl get pods in the argocd namespace, then describe the pod that keeps crashing.
Hints: kubectl, argocd

### k8s-helm
How: as written.
Text: Bump the helm chart to the next version, sync it with argocd, and watch the istio sidecar come up.
Hints: helm, argocd, istio

### homelab
How: as written.
Text: SSH into the proxmox host, check the ZFS pool, and restart the nginx container.
Hints: SSH, proxmox, ZFS, nginx

### acronyms
How: say each acronym as letters.
Text: The API returns JSON over HTTPS, the CLI reads YAML, and the VM gets its address from DHCP.
Hints: API, JSON, HTTPS, CLI, YAML, VM, DHCP

### observability
How: as written.
Text: Grafana shows the dashboards, Prometheus scrapes the metrics, and Loki keeps the logs.
Hints: Grafana, Prometheus, Loki

### fast
How: as fast as you can while staying clear.
Text: When the build fails on the main branch, check the logs first, then rerun the tests, and only then open a ticket.

### quiet
How: softly, or with the Mac an arm's length away.
Text: This is a quiet recording, spoken softly, to see whether utter still hears every word.

### fan-noise
How: next to a fan, air conditioner or open window, at your normal voice.
Text: There is background noise in this recording, so a few words may be harder to hear than usual.

### music
How: with music playing at a normal level in the same room.
Text: Music is playing while I speak, and utter should write down only what I say.

### long-read
How: read the whole passage at your normal pace, with normal pauses. About two minutes.
Text: I want to describe how my week went, so that I have a record of it. On Monday I spent most of the morning on the homelab. The proxmox host had been slow for days, and it turned out that one disk in the ZFS pool was failing. I ordered a replacement and moved the important containers to the other node. In the afternoon I worked on the k8s cluster. The argocd sync kept failing because a secret had expired, so I rotated it, and after that everything came back. On Tuesday I had three meetings, which left little time for real work. The second one was useful: we agreed to move the logging stack to Loki and to keep Prometheus for metrics. On Wednesday I wrote documentation, which nobody enjoys, but it saves time later. On Thursday I finally fixed the backup script. It had been copying the same folder twice and filling the disk. Friday was quiet. I read about speech recognition, and about how models are measured by the share of words they get wrong. That is, in fact, what this recording is for.

### silence
How: record ten seconds of your room without speaking.
Text:
