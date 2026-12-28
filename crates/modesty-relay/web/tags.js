// "@Sam", "@Sam's Modesty", "@everyone": who is spoken to in a message, and what the list behind
// an "@" offers. Tags are read from the words themselves, the same way as in
// `modesty-peer/src/tag.rs`; both are tested with `modesty-peer/tests/tags.json`.

const plain = text => [...text].map(c => /[\u2018\u2019\u02bc`]/.test(c) ? "'" : /\s/.test(c) ? ' ' : [...c.toLowerCase()][0]).join('')

/** People with a name that can be told from "Modesty": the whole name, and the first name when nobody else has it. */
function names(people) {
  const here = people.filter(p => p.here !== false)
  const first = p => p.name.trim().split(/\s+/)[0] ?? ''
  return here.map(p => {
    const full = p.name.trim().split(/\s+/).join(' '), short = first(p)
    const isOwn = here.filter(other => plain(first(other)) === plain(short)).length === 1
    return { p, full, short: isOwn && short !== full && plain(short) !== 'modesty' ? short : null }
  }).filter(n => n.full && plain(n.full) !== 'modesty')
}

/** A guest has no Modesty and can not speak to one. */
const mayAsk = (author, people) => people.some(p => p.id === author && p.here !== false && !p.guest)

/** Who is spoken to in a message of `author`: `{ text, who, modesty }`, with `who` null for everyone. */
export function tagsIn(text, author, people) {
  if (!text.includes('@')) return []
  const labels = [], asks = mayAsk(author, people)
  const add = (label, who, modesty = false) => labels.push({ letters: [...plain(label)], who, modesty })
  for (const { p, full, short } of names(people)) {
    for (const name of short ? [full, short] : [full]) {
      add(name, p.id)
      if (asks && !p.guest) add(`${name}'s modesty`, p.id, true)
    }
  }
  if (asks) add('modesty', author, true)
  add('everyone', null)
  add('everybody', null)
  // The longest first: "@Sam Lee" is not "@Sam".
  labels.sort((a, b) => b.letters.length - a.letters.length)

  const letters = [...text], small = letters.map(plain), out = []
  const fits = (at, l) => l.letters.every((c, i) => small[at + i] === c) && !/[\p{L}\p{N}_]/u.test(letters[at + l.letters.length] ?? '')
  letters.forEach((c, at) => {
    // Not in the middle of a word: that is an address, as in a mail or a link.
    if (c !== '@' || (at && !STARTS.test(letters[at - 1]))) return
    const found = labels.find(l => fits(at + 1, l))
    if (!found) return
    const words = letters.slice(at, at + 1 + found.letters.length).join('')
    for (const l of labels.filter(l => l.letters.join('') === found.letters.join(''))) {
      if (!out.some(t => t.who === l.who && t.modesty === l.modesty && t.text.toLowerCase() === words.toLowerCase())) out.push({ text: words, who: l.who, modesty: l.modesty })
    }
  })
  return out
}
const STARTS = /[\s([{"'\u201c\u201e\u2018,:;!?]/

export const isFor = (tag, id) => !tag.modesty && (tag.who === null || tag.who === id)

/** What a guest can pick: the others, and everyone. */
export function tagChoices(author, people) {
  const list = names(people).filter(n => n.p.id !== author).map(({ p, full, short }) => ({ text: `@${short ?? full}`, name: full, who: p.id, guest: !!p.guest }))
  if (list.length > 1) list.push({ text: '@Everyone', name: 'Everyone', who: null })
  return list
}

/** What stands behind the last "@" before the cursor, while a name is being written. */
export function tagStart(before) {
  const at = before.lastIndexOf('@')
  if (at < 0 || (at && !STARTS.test(before[at - 1]))) return null
  const query = before.slice(at + 1)
  return query.length > 40 || /[\n@]/.test(query) ? null : { at, query }
}

/** The choices that go with what is written so far, by the start of any word of a name. */
export function matching(choices, query) {
  const wanted = plain(query)
  return choices.filter(c => plain(c.name).startsWith(wanted) || plain(c.name).split(' ').some(w => w.startsWith(wanted)))
}

/** The text cut at its tags: `{ text }` and `{ text, tag }`. */
export function cutAtTags(text, tags) {
  const out = []
  let rest = text, from = 0
  const isWord = c => /[\p{L}\p{N}_]/u.test(c ?? '')
  while (tags.length) {
    const small = rest.toLowerCase()
    const next = tags.map(tag => ({ tag, at: small.indexOf(tag.text.toLowerCase(), from) })).filter(n => n.at >= 0)
      .sort((a, b) => a.at - b.at || b.tag.text.length - a.tag.text.length)[0]
    if (!next) break
    const end = next.at + next.tag.text.length
    if ((next.at && !STARTS.test(rest[next.at - 1])) || isWord([...rest.slice(end)][0])) { from = next.at + 1; continue }
    if (next.at) out.push({ text: rest.slice(0, next.at) })
    out.push({ text: rest.slice(next.at, end), tag: next.tag })
    rest = rest.slice(end)
    from = 0
  }
  if (rest) out.push({ text: rest })
  return out
}
