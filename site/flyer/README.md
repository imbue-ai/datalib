# The flyer

One A4 page to pin on a notice board, with a QR code for the landing page.

```sh
site/flyer/build.sh ~/Desktop
```

writes two PDFs, the same but for the picture of the app:

- `datalib-flyer-a4-chat.pdf`: the Bennet family's WhatsApp chat.
- `datalib-flyer-a4-search.pdf`: the search for "Darcy".

It needs a Mac with Google Chrome. The PDFs are not in the repo: they are
large, and the command makes them again.

- **The wording comes from the landing page.** When a claim there changes,
  change it in `flyer.html` too.
- **The pictures, icons and Imbue wordmark are the landing page's own**, so
  none has a second copy here. `bazelisk run //site:screenshots` can move
  what a picture shows. The flyer crops it, so look at both PDFs after.
- **`qr.svg` holds `https://imbue-ai.github.io/datalib/`.** To make it again:

  ```sh
  uvx segno --error q --border 4 --dark '#2f1414' --light white --no-size \
    --output site/flyer/qr.svg https://imbue-ai.github.io/datalib/
  ```

Print it on A4 at 100%, and scan the first copy with a phone before
printing the rest.
