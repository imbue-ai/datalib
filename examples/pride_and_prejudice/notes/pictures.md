> **A record, written 2026-12-10**, of how this library's pictures got
> their look and their model, with the candidates that were not chosen.
> It is not kept up to date: `../README.md` §"The pictures" says how the
> pipeline works now.

# How the pictures' look was chosen

## Where it started

The library was merged with a pipeline that had never run. Every picture
was a placeholder. `make_images.py` would have drawn each face on its own
from text, as a watercolour portrait miniature, with Qwen-Image. It would
then have drawn each scene with Qwen-Image-Edit-2509, given the faces of
the people in it. Both models are Apache 2.0.

Nineteen faces drawn one at a time from text share only the words of the
style. The idea was to draw the core cast together first, as one picture,
and take every face from it, so they share one look.

## Watercolour, with the pinned models

The first try drew the family and its two suitors as one watercolour
"conversation piece", nine people in a single row, with Qwen-Image on
four seeds ([sheet](1_watercolour_candidates.jpg)). The style came out
well. The cast did not. Of the two seeds looked at closely:

- **Seed 1811** has six of the nine. Darcy came out grey-haired and in
  Elizabeth's place, and Mary, Kitty and Lydia are missing.
- **Seed 1812** has nine figures, but only the first four are anyone in
  particular. The other five recede down the room, small and generic.

Before going further, the maintainer turned the look itself down: they
wanted photographs, in the direction of a naturalistic period film (the
2005 *Pride & Prejudice*, and the rustic, pastoral countryside of *All
Creatures Great and Small*). That means the look, not the casts: every
prompt says its people are original characters, not any actor or real
person, as `cast.toml` already required.

## What the state of the art offered, December 2026

| model | released | license | what it is |
|---|---|---|---|
| Qwen-Image-2.1 | Sep 2026 | Qwen Research | Reported first among open-weights models on Artificial Analysis's v2.0 boards for both drawing and editing. 7B, draws and edits in one model, takes up to ten reference pictures. |
| Ideogram 4.6 dev | 2026 | non-commercial | Led the open-weights board before Qwen-Image-2.1. |
| FLUX.2 dev / klein | Nov 2025 / Jan 2026 | non-commercial | Up to eight reference pictures. |
| HiDream-O1-Image-Dev | May 2026 | MIT | Near the top of one open-weights board; 8B, with editing and multi-reference. Needs the Gemma weights and its own code rather than diffusers. |
| Qwen-Image-2512, Qwen-Image-Edit-2511 | Dec 2025 | Apache 2.0 | Qwen's last Apache releases; the edit model improved keeping a person the same. |
| Qwen-Image, Qwen-Image-Edit-2509 | Aug / Sep 2025 | Apache 2.0 | What the merged pipeline pinned. |

Hosted models (OpenAI's GPT Image 2.5, Google's Nano Banana 2 and Pro,
Seedream 5.0) led the editing and consistency comparisons, but nobody
can draw the same picture again from a recorded seed with them.

Sources:
[Artificial Analysis open-weights board](https://artificialanalysis.ai/image/leaderboard/text-to-image?open-weights=true),
[AlphaSignal on Qwen-Image-2.1](https://alphasignal.ai/news/alibaba-s-qwen-image-2-1-tops-two-open-weight-image-leaderboards),
[Qwen-Image-2.1's model card](https://huggingface.co/Qwen/Qwen-Image-2.1),
[HiDream-O1-Image-Dev's model card](https://huggingface.co/HiDream-ai/HiDream-O1-Image-Dev),
[TechStackUps' consistency comparison](https://techstackups.com/comparisons/gemini-vs-openai-vs-flux-vs-runway-character-consistency-may-2026/).
The licenses are as each model's Hugging Face page gave them that day.

## The license

Qwen-Image-2.1's license grants use of the model "FOR NON-COMMERCIAL
PURPOSES ONLY", defined as "research or evaluation purposes only". It
puts no terms on what the model draws; its one clause about outputs is
about training another model on them. So the question was not whether
the pictures may be published but whether drawing them for this example
is research or evaluation. The maintainer judged that it is, for this
purpose. The Apache 2.0 pair above can redraw every prompt if that ever
changes: `pictures.py` names the model once.

## Photographs, with Qwen-Image-2.1

The same nine, now in two rows (the parents and Mary seated, the rest
standing), each placed by row and from the left, in a shabby Longbourn
that is half a working farm
([sheet](2_photographic_candidates.jpg)). All four seeds got all nine
people, each recognisable from Austen's words. Seed 1813 was chosen:
the best Bingley (red-gold hair), Mr. Bennet's spectacles on his
forehead (seed 1342 gave him two pairs), Lydia in her sash, and green
fields in the window. Seed 1811 has an anachronistic shaded lamp.
Every seed made Jane strawberry-blonde, where Austen has her fair.

## Each face from the photograph

Each family face is drawn by giving Qwen-Image-2.1 the photograph and
asking for one person, named by where they stand in it, in the same
style. Three things needed fixing:

1. **The first try put the whole family behind Elizabeth**, a second
   Elizabeth among them ([picture](3_first_face_with_family_behind.jpg)),
   because the prompt asked for "the room of Image 1 behind them". It
   now says the person is alone and only the blurred wall and window are
   behind them.
2. **The faces came out waist-up**, not head and shoulders
   ([sheet](4_first_round_faces.jpg)). `make_images.py` now keeps the
   top middle of each, cut square.
3. **The ten people not in the photograph borrowed its faces.** The
   prompt said the photograph was "given only for its style", and the
   model gave Colonel Fitzwilliam and Mr. Collins Darcy's face, Lady
   Catherine and Mrs. Reynolds Mrs. Bennet's, Mr. Gardiner Mr. Bennet's,
   and Georgiana and Mrs. Gardiner Elizabeth's. Drawn from the same
   style words with no picture given, each got a face of their own, and
   the look still matched ([sheet](5_strangers_given_portrait_vs_words_alone.jpg):
   given the photograph on the left of each pair, words alone on the
   right).

Then, one person at a time ([sheet](7_tweaks.jpg)):

- **Mrs. Reynolds** came out middle-aged. "About sixty-five, white
  hair, a lined, weathered, kindly face" fixed it.
- **Colonel Fitzwilliam** still looked like Darcy. Austen says he is not
  handsome; "a plain, open, pleasant face, a slightly large nose, short
  brown hair already thinning" and a scarlet regular-army coat made him
  his own man.
- **Georgiana** asked to be "tall and well built, taller and broader
  than other girls" came out a woman in her twenties. "Just sixteen,
  with a young, girlish, unlined face, still half a child, tall for her
  age" brought her back.
- **Jane**: editing her finished face to change only the hair turned it
  platinum. Drawing her again from the photograph, keeping "the same
  face, age and clothes as in Image 1, but her hair is warm honey
  blonde, golden, not red" (`keep` in `cast.toml`) got it on the
  second of three seeds.
- **Elizabeth** is taken from seed 1811's photograph instead
  ([sheet](6_elizabeth_from_1813_vs_1811.jpg)): the maintainer liked her
  better there, and she has Austen's "faintly amused half-smile".

## Scenes with feeling in them

*Added 2026-12-16.* A search for "emotionally intense moments with
Darcy" found the right words and few pictures worth the name: in most
scenes people stood side by side and looked at the camera, as they do in
the portraits given. Four were drawn for it, several seeds each: the
proposal refused at Hunsford, Jane's news at Lambton, the proposal
accepted in the lane, and Mr. Darcy laughing at Pemberley.

- **Say where each person faces.** "Seen in profile", "gazing at each
  other", "neither looks toward the camera" and "only these two people"
  kept the portraits' pose out. Asked for a quarrel without the first,
  four draws of five had Mr. Darcy looking at the camera.
- **Say what the face does, not what the person feels.** "A furious
  quarrel", eyes "blazing", drew two calm people talking. "Shouting, her
  brows drawn hard together, tears of anger on her cheeks" drew a
  quarrel. It took three rounds and fifteen draws; the other three scenes
  took four each.

The chosen draw's seed is in `images.toml`.

## Places, in every weather

*Added 2026-12-17.* Of 29 scenes, only Pemberley from the rise and the
house had no one in them, and the pictures looked alike: every scene
came out in the same warm, earthy grade, the one `style` asks for. Fourteen
places were added with no one in them, across the seasons, the weather
and the hours: mist at dawn, a November of rain, Christmas snow, Kentish
blossom, bluebells, rain on a lake, a June thunderstorm, Kenilworth at
dusk, a heron at Matlock, the Peak's heather at sunset, Pemberley's deer,
its library, Lambton by moonlight and a sunset from Oakham Mount.

- **They name `look = "place"`**: the same phone and period film as
  `style`, with "a warm earthy palette" taken out and the colours tied
  to the hour, the season and the weather. It kept the look and ended the
  sameness.
- **A thing named in the look turns up in every picture.** The first
  draft listed "buildings, fences, carts, tack, books, candles" as things
  to keep true to the period. Of the 39 draws whose prompt named no cart,
  21 had a farm cart in them, in a bluebell wood and on the top of the
  Peak among them. "Whatever people
  have made is exact to the Regency period" names nothing.
- **Filming locations, by description.** Some prompts describe places the
  adaptations used: Stourhead's temple and bridge (the 2005 proposal in
  the rain) for the lake at Rosings, Chatsworth's bridge and deer park
  for Pemberley's, its library for Pemberley's, and Stanage Edge (the 2005
  film's rock) for the Peak. The model was given words, never a
  photograph. Kenilworth and Matlock are on Elizabeth's tour in the novel.
- **Where each was taken.** Each photograph's `spot`, `lat` and `lon` put
  it where it was taken: the real Kenilworth, High Tor and Stanage Edge,
  Chatsworth's bridge for Pemberley's, and spots by the story's own
  Longbourn, Hunsford and Rosings.

## Drawing again from the record

The chosen pictures were tried in a scratch script and filed into
`images/` with the exact prompt, seed and pictures given that
`pictures.py` produces, so `make_images.py` keeps them. Three faces'
prompts differed from what had been drawn by one capital letter, so
`make_images.py` drew those three again, its first real run. The new
pictures are nearly the same as the old ones: the same seed and nearly
the same words give nearly the same picture.

## Traps

- **`starmap` starts as many containers as it likes**, and each new one
  downloads the weights (about 60 GB) into the volume. `max_containers=1`
  keeps it to one.
- **Stopping a run while Modal builds its image** stops that build for
  every other run waiting on the same image: the next run failed with
  "Image build ... terminated due to external shut-down".
- **`QwenImage21Pipeline`** is in diffusers' main branch, not in a
  release, so the image pins a commit. Its text encoder's video
  processor needs `torchvision`, and loading fails without it.
- **"aclose(): asynchronous generator is already running"** tracebacks
  print as Modal's client 1.3.0 exits after every run. Every picture had
  already arrived; they are noise.
