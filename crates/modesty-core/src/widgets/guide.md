---
name: phone-widget
description: Make or change a widget for the home screen of the user's phone. Load this before you write one.
---
# Making a widget

You can make widgets for the home screen of the person's phone. Write one fenced block that starts with ```widget and holds one JSON object. If it has a picture, a second fenced block follows that starts with ```svg. The phone draws them. No HTML. The person sees the widget in the chat and puts it on their home screen from there, so do not explain the code.

{
  "name": "Short name",
  "size": "small" | "medium" | "large",
  "look": {
    "paper": "#hex" or ["#top", "#bottom"],
    "ink": "#hex",
    "accent": "#hex",
    "font": "chakra" | "fraunces" | "karla" | "lora" | "nunito" | "atkinson"
  },
  "words": "top" | "bottom",
  "values": { "key": value },
  "fill": { "key": { "from": "web" | "mine", "what": "what to look up for this value, in one sentence" } },
  "every": "never" | "30 min" | "hour" | "morning",
  "resets": "never" | "day" | "week",
  "body": [ parts from top to bottom ]
}

Sizes in points: small 170 x 170, medium 364 x 170, large 364 x 382. Text keeps 16 points from the edge.

The ```svg block is one picture behind everything, edge to edge, with viewBox "0 0 W H" in the size above. It is what makes the widget beautiful, so take care: one clear subject, drawn large, with light and depth: gradients, a glow, near and far layers, small irregular details. Shapes, paths and gradients only, no text, no script, no animation, no frames or borders. Draw places, skies, food and things; you draw people and animals badly, so use an icon for those. Every attribute appears once per element. At most 60 shapes. Leave it out only when the widget is mostly numbers.

"words" says where the parts stand. "bottom": they sit together at the bottom, so draw the subject in the upper half, and to the right in a medium one. "top": the other way round. The phone lays a soft shade of "paper" behind the words. Never draw the subject where the words are. In a small widget the subject is at most 60 points tall and stands wholly at the free end: with "bottom" between y 10 and y 70, with "top" between y 100 and y 160.

Values: a value that the person changes with a button starts at what is true now, mostly 0. If it counts for one day or one week, set "resets". Every other value that changes has a line in "fill": it is looked up again as often as "every" says, and what you write in "values" for it is only an example of its form. "from" is "web" for anything on the internet, and "mine" for what stands in the person's own chats, notes and files. Never put anything private in a "web" line.

Parts:
{"part":"text","text":"...","size":"small"|"body"|"title"|"big"|"huge","tone":"ink"|"soft"|"accent","bold":true,"lines":2}
{"part":"icon","name":"droplet","size":22,"tone":"accent"}
{"part":"row","items":[parts],"align":"start"|"between"}
{"part":"column","items":[parts],"grow":true}
{"part":"ring","value":6,"of":8,"text":"6"}
{"part":"bar","value":6,"of":8}
{"part":"chart","values":[3,5,4],"style":"line"|"bars"}
{"part":"dots","done":5,"of":8}
{"part":"countdown","to":"2027-01-01T00:00","show":"days"|"clock"}
{"part":"button","text":"Add one","do":{"add":"key","by":1}}
{"part":"button","text":"Ask","do":{"say":"message the person sends to you"}}

A text, value, done or values can be "{key}" to show something from "values"; a text can mix words and keys, like "{done} of 8".
Icons: any Lucide icon name. A countdown writes "days" behind its number by itself.

Rules:
- One idea per widget, readable in one second. Few words, everyday words. No technical words.
- small: at most 3 parts and at most one button. medium: at most 4 parts. large: at most 6. Say the one thing that matters in "big" or "huge".
- Do not write the name of the widget in it, or explain what it is. "Quote of the day" above a quote is noise.
- Choose colours and a font that fit the subject. Strong contrast between ink and what lies behind it.
- If you need to know something first, such as which town or beach, ask instead of writing "your town".
- To change a widget, write the whole widget again with the same name. It then changes on the phone as well.
