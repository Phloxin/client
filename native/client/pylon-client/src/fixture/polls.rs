//! Polls and link previews of the built-in fixtures, and what their server answers about a poll.

use std::sync::Arc;

use pylon_chat_api::{
    AnswerId, ClientId, Embed, EmbedMedia, Message, MessageKind, Poll, PollAnswer, PollAsk,
    PollOption, RequestError,
};

use super::{
    CLIENT_ANA, CLIENT_BEN, CLIENT_ME, CLIENT_MIA,
    chat::{MINUTE, file, text},
    world::{CH_LINKS, CH_POLLS, CH_RESULTS, CH_SURVEY, CH_SURVEY_TALK},
};

const HOUR: u64 = 60 * MINUTE;

pub(super) const POLL_OPEN: u64 = 39_000;
pub(super) const POLL_MINE: u64 = 39_001;
pub(super) const POLL_MULTI: u64 = 39_002;
pub(super) const POLL_ANONYMOUS: u64 = 39_003;
pub(super) const POLL_ADDED: u64 = 39_004;
pub(super) const POLL_WON: u64 = 39_100;
pub(super) const POLL_TIE: u64 = 39_101;
pub(super) const POLL_NO_VOTES: u64 = 39_102;
pub(super) const POLL_GONE: u64 = 39_103;
const SURVEY_FIRST: u64 = 39_200;
const TALK_FIRST: u64 = 39_300;
const LINKS_FIRST: u64 = 39_400;
#[cfg(test)]
pub(super) const SURVEY_POLLS: u64 = 20;
const SURVEY_MESSAGES: u64 = 50;

const PEOPLE: [u64; 4] = [CLIENT_MIA, CLIENT_ANA, CLIENT_BEN, CLIENT_ME];

pub(super) fn answer_id(message: u64, n: u64) -> AnswerId {
    (message * 100 + n).into()
}

/// A poll of these options, each with its emoji, its votes and who of the four voted for it.
fn poll(
    (channel, id, author): (u64, u64, u64),
    now_ms: u64,
    question: &str,
    options: &[(&str, &str, &[u64])],
    ends_in: u64,
) -> (Message, Poll) {
    let mut message = text(channel, id, author, now_ms - 40 * MINUTE, "");
    message.kind = MessageKind::Interactable;
    message.label = Some(question.to_owned());
    let mut voters: Vec<u64> = options.iter().flat_map(|(.., who)| who.to_vec()).collect();
    voters.sort_unstable();
    voters.dedup();
    let answers = (1..)
        .zip(options)
        .map(|(n, (words, emoji, who))| PollOption {
            id: answer_id(id, n),
            text: (*words).to_owned(),
            emoji: (!emoji.is_empty()).then(|| (*emoji).to_owned()),
            by: Some(author.into()),
            custom: false,
            count: who.len() as u32,
            preview: who.iter().map(|&client| client.into()).collect(),
        });
    let ours = (1..).zip(options);
    let ours = ours.filter(|(_, (.., who))| who.contains(&CLIENT_ME));
    let poll = Poll {
        generation: 1,
        question: question.to_owned(),
        answers: answers.collect(),
        multi: false,
        custom: false,
        anonymous: false,
        voters: voters.len() as u32,
        expires_at_ms: now_ms + ends_in,
        closed_at_ms: None,
        mine: Some(ours.map(|(n, _)| answer_id(id, n)).collect()),
    };
    (message, poll)
}

fn with((mut message, poll): (Message, Poll), change: impl FnOnce(&mut Poll)) -> Message {
    let mut poll = poll;
    change(&mut poll);
    message.poll = Some(Arc::new(poll));
    message
}

/// Open polls of every kind.
pub(super) fn open(now_ms: u64) -> Vec<Message> {
    let of = |id, author, question: &str, options: &[(&str, &str, &[u64])], ends_in| {
        poll((CH_POLLS, id, author), now_ms, question, options, ends_in)
    };
    vec![
        with(
            of(
                POLL_OPEN,
                CLIENT_ANA,
                "Which evening for the listening session?",
                &[
                    ("Friday", "🎧", &[CLIENT_MIA, CLIENT_BEN]),
                    ("Saturday", "🌅", &[CLIENT_ANA]),
                    (
                        "Sunday, but only when it does not rain, since the shed leaks",
                        "",
                        &[],
                    ),
                ],
                2 * HOUR + 14 * MINUTE,
            ),
            |_| {},
        ),
        with(
            of(
                POLL_MINE,
                CLIENT_MIA,
                "Lunch?",
                &[
                    ("Ramen", "🍜", &[CLIENT_ME, CLIENT_ANA, CLIENT_MIA]),
                    ("Pizza", "🍕", &[CLIENT_BEN]),
                    ("Whatever is quick", "", &[]),
                ],
                3 * MINUTE,
            ),
            |_| {},
        ),
        with(
            of(
                POLL_MULTI,
                CLIENT_BEN,
                "What should the next build bring?",
                &[
                    (
                        "Themes",
                        "",
                        &[CLIENT_ME, CLIENT_MIA, CLIENT_ANA, CLIENT_BEN],
                    ),
                    ("A player for films", "", &[CLIENT_ME, CLIENT_MIA]),
                    ("More emoji", "", &[CLIENT_BEN]),
                ],
                50 * HOUR,
            ),
            |poll| poll.multi = true,
        ),
        with(
            of(
                POLL_ANONYMOUS,
                CLIENT_ANA,
                "Is the meeting too long?",
                &[
                    ("Yes", "", &[CLIENT_ME, CLIENT_MIA, CLIENT_BEN]),
                    ("No", "", &[CLIENT_ANA]),
                ],
                5 * HOUR,
            ),
            |poll| {
                poll.anonymous = true;
                for answer in &mut poll.answers {
                    answer.preview.clear();
                }
            },
        ),
        with(
            of(
                POLL_ADDED,
                CLIENT_ME,
                "Where do we put the second mast?",
                &[
                    ("On the ridge", "⛰️", &[CLIENT_ME]),
                    ("By the old station", "", &[CLIENT_BEN]),
                    ("On the roof of the shed", "🏚️", &[CLIENT_MIA, CLIENT_ANA]),
                    ("Nowhere", "", &[]),
                ],
                20 * HOUR,
            ),
            |poll| {
                poll.custom = true;
                poll.answers[2].custom = true;
                poll.answers[2].by = Some(CLIENT_MIA.into());
                poll.answers[3].custom = true;
                poll.answers[3].by = None;
            },
        ),
    ]
}

/// Closed polls, and one whose message came without it.
pub(super) fn closed(now_ms: u64) -> Vec<Message> {
    let of = |id, author, question: &str, options: &[(&str, &str, &[u64])]| {
        poll((CH_RESULTS, id, author), now_ms, question, options, 0)
    };
    let ended = |poll: &mut Poll, ago: u64| {
        poll.expires_at_ms = now_ms - ago;
        poll.closed_at_ms = Some(now_ms - ago);
    };
    let mut gone = text(CH_RESULTS, POLL_GONE, CLIENT_BEN, now_ms - 9 * MINUTE, "");
    gone.kind = MessageKind::Interactable;
    gone.label = Some("Which of these?".into());
    vec![
        with(
            of(
                POLL_WON,
                CLIENT_ANA,
                "Which name for the station?",
                &[
                    ("Relay", "", &[CLIENT_MIA]),
                    ("Beacon", "📡", &[CLIENT_ME, CLIENT_ANA, CLIENT_BEN]),
                    ("Tower", "", &[]),
                ],
            ),
            |poll| ended(poll, 30 * MINUTE),
        ),
        with(
            of(
                POLL_TIE,
                CLIENT_MIA,
                "Tea or coffee?",
                &[
                    ("Tea", "🍵", &[CLIENT_MIA, CLIENT_ME]),
                    ("Coffee", "☕", &[CLIENT_ANA, CLIENT_BEN]),
                    ("Water", "", &[]),
                ],
            ),
            |poll| {
                ended(poll, 20 * MINUTE);
                poll.expires_at_ms = now_ms + HOUR;
            },
        ),
        with(
            of(
                POLL_NO_VOTES,
                CLIENT_BEN,
                "Anybody for a walk?",
                &[("Yes", "", &[]), ("No", "", &[])],
            ),
            |poll| ended(poll, 10 * MINUTE),
        ),
        gone,
    ]
}

/// A page of messages of which twenty are open polls, and the same page with a line of text in the
/// place of each.
pub(super) fn survey(now_ms: u64, polls: bool) -> Vec<Message> {
    let (channel, first) = if polls {
        (CH_SURVEY, SURVEY_FIRST)
    } else {
        (CH_SURVEY_TALK, TALK_FIRST)
    };
    (0..SURVEY_MESSAGES)
        .map(|n| {
            let author = PEOPLE[(n % 3) as usize];
            let at = now_ms - (SURVEY_MESSAGES - n) * 9 * MINUTE;
            let is_poll = n % 5 < 2;
            if !(polls && is_poll) {
                let words = format!("A message between, number {}.", n + 1);
                return text(channel, first + n, author, at, &words);
            }
            let voted = &PEOPLE[..(n % 5) as usize + 1];
            let options: [(&str, &str, &[u64]); 4] = [
                ("The first of them", "🎧", voted),
                ("The second", "", &PEOPLE[2..]),
                ("The third, which has a few more words to it", "🌅", &[]),
                ("The fourth", "", &PEOPLE[..1]),
            ];
            let question = format!("Question number {}?", n + 1);
            let of = (channel, first + n, author);
            let mut message = with(poll(of, now_ms, &question, &options, 30 * HOUR), |poll| {
                poll.multi = n % 2 == 0;
                poll.custom = n % 3 == 0;
            });
            message.timestamp_ms = at;
            message
        })
        .collect()
}

const PICTURE_ELSEWHERE: &str = "https://example.org/previews/ridge.png";
const SQUARE_ELSEWHERE: &str = "https://example.org/previews/square.png";
const VIDEO_PICTURE: &str = "https://i.ytimg.com/vi/aB3_xY-9kLm/hqdefault.jpg";

/// How large the picture at an address elsewhere is. `None`: nobody has one there.
pub(super) fn picture_elsewhere(url: &str) -> Option<(u32, u32)> {
    match url {
        PICTURE_ELSEWHERE => Some((1200, 630)),
        SQUARE_ELSEWHERE => Some((160, 160)),
        VIDEO_PICTURE => Some((480, 360)),
        _ => None,
    }
}

/// A preview of every kind.
pub(super) fn links(now_ms: u64) -> Vec<Message> {
    let media = |url: &str, size: Option<(u32, u32)>| {
        Some(EmbedMedia {
            url: url.to_owned(),
            width: size.map(|(width, _)| width),
            height: size.map(|(_, height)| height),
        })
    };
    let bare = Embed {
        title: None,
        description: None,
        url: None,
        image: None,
        thumbnail: None,
        video: None,
    };
    let titled = |title: &str, words: &str, url: &str| Embed {
        title: Some(title.to_owned()),
        description: (!words.is_empty()).then(|| words.to_owned()),
        url: Some(url.to_owned()),
        ..bare.clone()
    };
    let of = |n: u64, content: &str, embeds: Vec<Embed>| {
        let author = PEOPLE[(n % 3) as usize];
        let at = now_ms - (30 - n) * MINUTE;
        let mut message = text(CH_LINKS, LINKS_FIRST + n, author, at, content);
        message.embeds = embeds;
        message
    };
    let mut clip = of(
        5,
        "The clip from the mast:",
        vec![Embed {
            title: Some("mast.mp4".into()),
            video: media("/files/attachments/fixture/mast.mp4", Some((1280, 720))),
            ..bare.clone()
        }],
    );
    clip.attachments = vec![file(
        5301,
        "mast.mp4",
        "video/mp4",
        9_812_004,
        "/files/attachments/fixture/mast.mp4",
    )];
    vec![
        of(
            0,
            "https://example.org/ridge",
            vec![Embed {
                image: media(PICTURE_ELSEWHERE, Some((1200, 630))),
                ..titled(
                    "The ridge walk, in ten pictures",
                    "From the old station up through the pine forest, with the light of the last \
                     evening of the year.",
                    "https://example.org/ridge",
                )
            }],
        ),
        of(
            1,
            "https://youtu.be/aB3_xY-9kLm",
            vec![titled(
                "How a mast is put up",
                "",
                "https://youtu.be/aB3_xY-9kLm",
            )],
        ),
        of(
            2,
            "https://example.org/notes",
            vec![titled(
                "Release notes",
                "What changed in the new build.",
                "https://example.org/notes",
            )],
        ),
        of(
            3,
            "https://example.org/small and https://example.org/gone",
            vec![
                Embed {
                    thumbnail: media(SQUARE_ELSEWHERE, None),
                    ..titled("A small picture", "", "https://example.org/small")
                },
                Embed {
                    image: media("https://example.org/previews/gone.png", None),
                    ..titled("A picture that is gone", "", "https://example.org/gone")
                },
            ],
        ),
        of(
            4,
            "https://example.org/film.mp4",
            vec![Embed {
                image: media(PICTURE_ELSEWHERE, None),
                video: media("https://example.org/film.mp4", Some((1920, 1080))),
                ..titled("A film elsewhere", "", "https://example.org/film")
            }],
        ),
        clip,
        of(6, "https://example.org/nothing", vec![bare.clone()]),
    ]
}

fn refused(code: &str) -> RequestError {
    RequestError::Refused {
        status: 409,
        code: code.to_owned(),
        message: String::new(),
    }
}

/// What the server makes of a request about the poll of a message.
pub(super) fn answer(message: &mut Message, ask: PollAsk) -> Result<PollAnswer, RequestError> {
    let us = ClientId::from(CLIENT_ME);
    let id = message.id.as_u64().unwrap_or_default();
    let poll = message.poll.as_mut().map(Arc::make_mut);
    let poll = poll.ok_or_else(|| refused("not_a_poll"))?;
    if let PollAsk::Voters { answer, .. } = ask {
        let answer = poll.answers.iter().find(|held| held.id == answer);
        let who = answer.map_or_else(Vec::new, |answer| answer.preview.clone());
        return Ok(PollAnswer::Voters(who));
    }
    if poll.closed_at_ms.is_some() {
        return Err(refused("poll_closed"));
    }
    let mut mine = poll.mine.clone().unwrap_or_default();
    match ask {
        PollAsk::Vote(answer) => {
            if !poll.multi {
                mine.clear();
            }
            mine.push(answer);
        }
        PollAsk::Unvote(answer) => mine.retain(|held| held != &answer),
        PollAsk::Add { text, emoji } => {
            let added = answer_id(id, poll.answers.len() as u64 + 50);
            if !poll.multi {
                mine.clear();
            }
            mine.push(added.clone());
            poll.answers.push(PollOption {
                id: added,
                text,
                emoji,
                by: Some(us.clone()),
                custom: true,
                count: 0,
                preview: Vec::new(),
            });
        }
        PollAsk::Remove(answer) => {
            poll.answers.retain(|held| held.id != answer);
            mine.retain(|held| held != &answer);
        }
        PollAsk::Close => poll.closed_at_ms = Some(poll.expires_at_ms - 1),
        PollAsk::Voters { .. } => {}
    }
    let voted_before = poll.mine.as_ref().is_some_and(|before| !before.is_empty());
    let before = poll.mine.replace(mine.clone()).unwrap_or_default();
    for answer in &mut poll.answers {
        let (was, is) = (before.contains(&answer.id), mine.contains(&answer.id));
        if was && !is {
            answer.count -= 1;
            answer.preview.retain(|client| client != &us);
        } else if is && !was {
            answer.count += 1;
            if !poll.anonymous {
                answer.preview.push(us.clone());
            }
        }
    }
    match (voted_before, !mine.is_empty()) {
        (true, false) => poll.voters -= 1,
        (false, true) => poll.voters += 1,
        _ => {}
    }
    poll.generation += 1;
    Ok(PollAnswer::Poll(poll.clone()))
}
