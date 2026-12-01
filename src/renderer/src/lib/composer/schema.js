import { getSchema } from '@tiptap/core'

import { composerExtensions } from './extensions.js'

// For building documents and states outside a live editor (tests). The
// live editor derives its own schema instance from the same extensions; pass
// `editor.schema` wherever a document goes into the editor's state.
export const composerSchema = getSchema(composerExtensions())
