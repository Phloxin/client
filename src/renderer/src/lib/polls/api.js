// The poll REST calls, under /channels/{id}/messages/{message_id}/poll. Every
// change answers with the whole poll, returned here as the model (model.js);
// errors throw as throwIfError makes them, with the server's `code` (such as
// poll_closed, poll_answer_not_found, duplicate_poll_option, poll_option_limit)
// and the HTTP `status` on the error.

import { authFetch } from '../auth.js'
import { jsonInit } from '../http.js'
import { apiBase, throwIfError } from '../serverConfig.js'
import { pollFromApi } from './model.js'

const pollUrl = (channelId, messageId) =>
  `${apiBase()}/channels/${encodeURIComponent(channelId)}/messages/${encodeURIComponent(messageId)}/poll`

const answerUrl = (channelId, messageId, answerId) =>
  `${pollUrl(channelId, messageId)}/answers/${encodeURIComponent(answerId)}`

async function pollRequest(url, init) {
  const res = await authFetch(url, init)
  await throwIfError(res)
  return pollFromApi(await res.json())
}

// Votes for an option. On a poll that takes one option this replaces our vote.
export const vote = (channelId, messageId, answerId) =>
  pollRequest(`${answerUrl(channelId, messageId, answerId)}/vote`, { method: 'PUT' })

// Takes back our vote for an option.
export const unvote = (channelId, messageId, answerId) =>
  pollRequest(`${answerUrl(channelId, messageId, answerId)}/vote`, { method: 'DELETE' })

// Adds an option, and our vote for it. `emoji` is a plain emoji or null.
export const addOption = (channelId, messageId, { text, emoji = null }) =>
  pollRequest(
    `${pollUrl(channelId, messageId)}/answers`,
    jsonInit('POST', emoji ? { text, emoji } : { text })
  )

// Removes an option someone added (author or moderator, poll open).
export const removeOption = (channelId, messageId, answerId) =>
  pollRequest(answerUrl(channelId, messageId, answerId), { method: 'DELETE' })

// Closes the poll before its time (author or moderator).
export const closePoll = (channelId, messageId) =>
  pollRequest(`${pollUrl(channelId, messageId)}/close`, { method: 'POST' })

// One page of who voted for an option, in id order: ids after `after`, at most
// `limit` of them. Refused (403) on an anonymous poll.
export async function listVoters(
  channelId,
  messageId,
  answerId,
  { after = null, limit = 50 } = {}
) {
  const query = new URLSearchParams({ limit: String(limit) })
  if (after != null) query.set('after', String(after))
  const res = await authFetch(`${answerUrl(channelId, messageId, answerId)}/voters?${query}`)
  await throwIfError(res)
  const body = await res.json()
  return Array.isArray(body?.user_ids) ? body.user_ids.map(String) : []
}
