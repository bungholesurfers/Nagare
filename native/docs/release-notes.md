# Release notes

How Nagare's release notes are written, and where each part of them shows.

## Where they live

| File | What it is | Where it shows |
|---|---|---|
| `.github/whats-new.md` | This release's notes, replaced each release (git and the releases keep the old ones) | The GitHub release, under the download block; its **Highlights** also in Nagare itself |
| `.github/release-notes.md` | The download block, the same every release | The top of the GitHub release |

The release workflow puts `whats-new.md` into the release's body as "What's new in X.Y.Z", and `nagare-release manifest`
puts its Highlights into `nagare-update.json`, the manifest Software Update checks against the release key. So the
lines Nagare shows are signed with the installer they describe; nothing unsigned is ever put on the desktop.

In Nagare, the Highlights show:

- on the update card on the desktop, under its title, with Install now, Later and Skip this version;
- in the settings, under Software Update, while an update is ready;

and What's new opens the release's page for the rest.

## The shape of `whats-new.md`

```markdown
One or two sentences: what this release is about, for someone deciding whether to read on.

## Highlights

- **Short label.** What changed, in one line of under 110 characters.

### A section (two or three words)

- **Label.** What changed, what it does, and the number that matters.

### Notes

- How it was built and checked, what changed underneath, what to know before updating.
```

- **Highlights:** two to four bullets, the changes a user would notice first. Each is one line of under 110
  characters, because the card has room for no more. Only these reach the app.
- **Sections:** named for what they hold ("Rising Sun", "Rendering", "Settings"), not for how big they are. Put the
  most interesting first, and end with Notes.
- **Length:** the whole file is under about 500 words. If it runs longer, cut detail before cutting changes.

## How to write them

Write for a technical reader who has never seen the code. Say exactly what changed, with no salesmanship.

- **Lead with the change.** "The glare's cells pass now takes 0.02 ms instead of 0.12", not "We've made the glare
  faster".
- **Numbers over adjectives.** Give a frame time, an fps at a stated resolution and GPU, a size in MB, a default.
  "Faster", "improved" and "better" say nothing unless a number follows.
- **Name things as the user meets them:** the setting's key (`sunGlint`), the tab and section (Scene → Start), the
  renderer, a file they touch (`boot-sound.wav`). Leave module names out unless a reader would act on them.
- **One idea a bullet,** under two lines, with a bold label of one to four words that ends in a full stop.
- **Defaults and behaviour that changed:** say what the old behaviour was and how to get it back.
- **Fixes:** first the symptom as the user saw it, then what changed. "The settings could lag at 5 fps on battery
  under the software renderer; they now draw at 30 while the scene stays capped."
- **Say what didn't change** when people will wonder: the console's look, saved settings, the config's place.
- **Credit sources:** a paper, a repository, a person, when a feature rests on their work.
- **Present tense, active voice.** "Nagare reads…", "The card shows…". Don't open every bullet with "Nagare now".

Never write:

- excitement or praise: "we're excited", "we're thrilled", "huge", "massive", "game-changer", "the biggest yet";
- filler verbs and adjectives: "leverage", "elevate", "delve", "seamless", "robust", "streamlined", "powerful",
  "intuitive", "enhanced", "a host of", "various", "several improvements", "under the hood" as a heading;
- formulas: "This release brings…", "Say hello to…", "Introducing…", rhetorical questions, "and more!";
- emoji, except in the download block;
- chains of em dashes, or a colon and a list where one plain sentence would do.

## Checking them

Before tagging, read the notes against the diff since the last tag (`git log vX.Y.Z..HEAD`, and the README's changed
sections). Every claim must be true of this build: a number measured on it, a default read from `settings.rs`, a
feature that is actually in. Then read them once aloud. Anything that sounds like an advertisement goes.
