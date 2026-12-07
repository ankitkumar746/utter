# Golden recordings: script

These are the clips you record of your own voice. utter's golden test compares what it
writes with the **Text** of each clip.

The recordings stay on your Mac in `~/Library/Application Support/utter/golden/`. They
never go into this repo, and the test never prints their text.

## How to record

1. Open QuickTime Player and choose File → New Audio Recording. Use the microphone you
   normally use.
2. Read the **Text** as written, following the **How** note, then stop and save the
   recording (File → Save). Small slips are fine: see step 4. In the Save dialog, pick
   a folder that is only on this Mac, such as Downloads, not iCloud Drive (and not
   Desktop or Documents if iCloud syncs them), so the recording is never uploaded.
3. Add the recording:

   ```
   just golden-add <name> <file>
   ```

   For example: `just golden-add numbers-phone ~/Downloads/numbers-phone.m4a`. It
   converts the audio, checks the recording's length and level, and saves its own copy
   with the clip's text. Then delete the original file (move it to the Bin and empty
   it), so only the private copy is left.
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
Text: Open slash etc slash hosts and add a line for the new server.

### path-home
How: say "tilde", "slash" and "dot" as words.
Text: The settings file is tilde slash dot config slash app dot toml.

### comma-words
How: say "comma" and "full stop" as words.
Text: Buy milk comma eggs comma bread and coffee full stop then call home full stop
Note: the measure of spoken punctuation.

### k8s-mesh
How: say k8s the way you normally do ("k eight s" or "kates").
Text: A k8s cluster can use istio for the service mesh and argocd for deployments.
Hints: k8s, istio, argocd

### k8s-kubectl
How: say kubectl the way you normally do.
Text: Run kubectl get pods in the argocd namespace, then describe the pod that keeps crashing.
Hints: kubectl, argocd

### k8s-helm
How: as written.
Text: Bump the helm chart to the next version, sync it with argocd, and watch the istio sidecar come up.
Hints: helm, argocd, istio

### servers
How: as written.
Text: SSH into the server, check the disk pool, and restart the web container.
Hints: SSH

### acronyms
How: say each acronym as letters.
Text: The API returns JSON over HTTPS, the CLI reads YAML, and the VM gets its address from DHCP.
Hints: API, JSON, HTTPS, CLI, YAML, VM, DHCP

### monitoring
How: as written.
Text: One tool shows the dashboards, another collects the metrics, and a third keeps the logs.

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
Text: This is a longer reading, so that the test has one clip that runs for a couple of minutes. It describes an ordinary week of work on computers. On Monday most of the morning went on a slow server. It had been slow for days, and in the end one of its disks turned out to be failing. A replacement was ordered, and the important services were moved to another machine. In the afternoon the work moved to the k8s cluster. The argocd sync kept failing because a secret had expired, so the secret was replaced, and after that everything came back. On Tuesday there were three meetings, which left little time for real work. The second one was useful: it settled where the logs should go and how long to keep them. On Wednesday the day went on documentation, which nobody enjoys, but it saves time later. On Thursday a backup script was finally fixed. It had been copying the same folder twice and filling the disk. Friday was quiet. It was a good day to read about speech recognition, and about how models are measured by the share of words they get wrong. That is, in fact, what this recording is for.

### silence
How: record ten seconds of your room without speaking.
Text:
