# Contributing a New Locale

VR2Chatty uses [Project Fluent](https://projectfluent.org/) (`.ftl` files) for UI
localization. Adding a new locale is straightforward and does not require any
code changes.

## Step-by-Step

1. **Copy the default locale** — `en-US.ftl` — as your starting point:

   ```
   cp src/i18n/en-US.ftl src/i18n/{locale}.ftl
   ```

   Replace `{locale}` with a BCP 47 language tag (e.g., `ja-JP`, `ko-KR`,
   `fr-FR`).

2. **Translate the values** — Open your new `.ftl` file and replace each
   Fluent message **value** (the text after the `=`) with the translated
   string. **Do not modify the keys** (the identifier left of `=`).

   Example:
   ```fluent
   # en-US.ftl
   display-translated-label = Translated

   # ja-JP.ftl
   display-translated-label = 翻訳文
   ```

3. **Preserve Fluent syntax** — Keep `{ $variable }` placeholders and
   built-in Fluent constructs intact. Only translate the natural-language
   text surrounding them.

4. **Test** — Restart VR2Chatty. Your locale will appear in the UI Language
   dropdown in the Settings panel. Select it to verify your translations
   render correctly.

## Key Rules

- **Every key from `en-US.ftl` MUST be present** in your locale file.
  Missing keys will fall back to the English value, and a warning will be
  logged at startup.
- **Do not add new keys** — if a new UI string is needed, it should be added
  to `en-US.ftl` first, then propagated to all other locales.
- **Encoding** — `.ftl` files are UTF-8. Please use a text editor that
  preserves this encoding.

## Fluent Resources

- [Fluent Syntax Guide](https://projectfluent.org/fluent/guide/)
- [Fluent Playground](https://projectfluent.org/play/) — interactive editor
  for testing Fluent translations
