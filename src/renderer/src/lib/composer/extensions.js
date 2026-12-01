import { Extension } from '@tiptap/core'
import Document from '@tiptap/extension-document'
import Paragraph from '@tiptap/extension-paragraph'
import Text from '@tiptap/extension-text'
import Mention from '@tiptap/extension-mention'

import { historyIsolationPlugin } from './historyIsolation.js'
import { composerKeysPlugin } from './keys.js'
import { markdownStylePlugin } from './markdownStyle.js'
import { MENTION_SUGGESTION } from './mentionQuery.js'
import { normalFormPlugin } from './normalForm.js'

// Keys both boxes share. Above the stock Mention (priority 101), whose own
// Backspace handler would otherwise run first.
const ComposerKeys = Extension.create({
  name: 'composerKeys',
  priority: 102,
  addProseMirrorPlugins: () => [composerKeysPlugin()]
})

// The document rules: wire normal form, then history isolation. The order of
// the two plugins matters (see historyIsolationPlugin).
const ComposerRules = Extension.create({
  name: 'composerRules',
  addOptions: () => ({ holdNormalForm: undefined }),
  addProseMirrorPlugins() {
    return [normalFormPlugin({ hold: this.options.holdNormalForm }), historyIsolationPlugin()]
  }
})

// The markdown typed into the box, styled as the sent message will render it.
const ComposerMarkdownStyle = Extension.create({
  name: 'composerMarkdownStyle',
  addProseMirrorPlugins: () => [markdownStylePlugin()]
})

// The one extension list behind both the composer and the message editor. No
// StarterKit and no marks: the document is the markdown source as typed, and
// formatting stays visible text.
//
// `mention` carries the view's Mention options (rendering, the popup's
// items/render/command). The rules both boxes must share are applied last, so a
// box cannot override them. `holdNormalForm(tr)` returns true for a
// transaction the normal form must wait out (an IME composition).
export function composerExtensions({ mention = {}, holdNormalForm } = {}) {
  return [
    Document,
    Paragraph,
    Text,
    Mention.configure({
      ...mention,
      // The stock Backspace handler turns a mention back into its `@` trigger;
      // one Backspace must remove the whole mention.
      deleteTriggerWithBackspace: true,
      suggestion: { ...mention.suggestion, ...MENTION_SUGGESTION }
    }),
    ComposerKeys,
    ComposerRules.configure({ holdNormalForm }),
    ComposerMarkdownStyle
  ]
}
