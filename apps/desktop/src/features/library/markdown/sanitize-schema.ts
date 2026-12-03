import { defaultSchema, type Options } from 'rehype-sanitize'

type Attributes = NonNullable<Options['attributes']>

// GitHub's schema sets both: read them as the arrays and map they are.
const base = defaultSchema.attributes as Attributes
const tagNames = defaultSchema.tagNames as string[]
const linkAttributes = base['a'] as NonNullable<Attributes[string]>
const summaryAttributes = base['summary'] as NonNullable<Attributes[string]>

/**
 * GitHub's sanitising rules, plus what the library's plugins add: callouts (`<details>` with
 * `open`, `<summary>`, `<aside>`, each with `data-callout`), `[[links]]` (`data-wikilink`,
 * `data-heading`), verdicts (`data-verdict`) and exercise blanks (`data-item`, `data-number`).
 * No `on*` handler, `style` or script survives, and links keep only http(s), mailto and
 * relative URLs.
 */
export const sanitizeSchema: Options = {
  ...defaultSchema,
  tagNames: [...tagNames, 'aside'],
  attributes: {
    ...base,
    a: [...linkAttributes, 'dataWikilink', 'dataHeading'],
    details: ['dataCallout'],
    aside: ['dataCallout'],
    summary: [...summaryAttributes, 'dataCalloutTitle'],
    p: ['dataCalloutTitle'],
    span: ['dataVerdict', 'dataItem', 'dataNumber'],
  },
}
