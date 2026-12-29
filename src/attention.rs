//! Remembers what the user read and, when a prompt is submitted, works out which
//! Blocks of that chat it was.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::blocks::Line;
use crate::summary::{Observation, payload};
use crate::text::{clip, normalize, without_gutter};
use crate::transcript::Transcript;

/// One recognised line under the user's gaze.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub at: Duration,
    pub window: u32,
    /// Changes whenever gaze is lost or the active window changes, so that
    /// reading time is never counted across the break.
    pub epoch: u64,
    pub line: String,
}

/// A prompt the user has just submitted.
#[derive(Clone, Debug)]
pub struct Prompt {
    pub chat: String,
    pub transcript: Option<PathBuf>,
    pub at: Duration,
}

/// The reading log and every chat that has submitted a prompt.
#[derive(Default)]
pub struct Attention {
    log: Mutex<Log>,
    // Separate from the log: reading a long transcript for the first time can
    // take a while and must not hold up new samples or submission times.
    transcripts: Mutex<HashMap<String, Transcript>>,
}

#[derive(Default)]
struct Log {
    samples: VecDeque<Sample>,
    tracking_since: Option<Duration>,
    last_prompts: HashMap<String, Duration>,
}

impl Attention {
    /// About 40 minutes of continuous reading.
    pub const CAPACITY: usize = 8192;

    /// Does nothing if already tracking.
    pub fn start_tracking(&self, now: Duration) {
        lock(&self.log).tracking_since.get_or_insert(now);
    }

    pub fn stop_tracking(&self) {
        lock(&self.log).tracking_since = None;
    }

    pub fn record(&self, sample: Sample) {
        let mut log = lock(&self.log);
        // A capture that was in flight when tracking stopped.
        if log.tracking_since.is_none() {
            return;
        }
        if log.samples.len() == Self::CAPACITY {
            log.samples.pop_front();
        }
        log.samples.push_back(sample);
    }

    /// Everything in the log, oldest first.
    pub fn samples(&self) -> Vec<Sample> {
        lock(&self.log).samples.iter().cloned().collect()
    }

    /// Returns the context to attach to the prompt, if any reading matched.
    pub fn submit(&self, prompt: &Prompt) -> Option<String> {
        let samples = self.take_reading(prompt);
        let mut transcripts = lock(&self.transcripts);
        let path = prompt.transcript.clone()?;
        let known = transcripts
            .entry(prompt.chat.clone())
            .or_insert_with(|| Transcript::new(path.clone()));
        if known.path() != path {
            *known = Transcript::new(path);
        }
        let samples = samples?;
        known.refresh().ok()?;
        for (chat, transcript) in transcripts.iter_mut() {
            // Another chat whose file is gone can no longer be on screen.
            if *chat != prompt.chat && transcript.refresh().is_err() {
                *transcript = Transcript::new(transcript.path().to_owned());
            }
        }
        let target = &transcripts[&prompt.chat];
        let others = transcripts
            .iter()
            .filter(|(chat, _)| **chat != prompt.chat)
            .map(|(_, transcript)| transcript);
        let chats: Vec<&Transcript> = std::iter::once(target).chain(others).collect();
        payload(observe(&samples, &chats))
    }

    /// Reads a chat's transcript ahead of its next prompt.
    pub fn prepare(&self, chat: &str) {
        if lock(&self.log).tracking_since.is_none() {
            return;
        }
        if let Some(transcript) = lock(&self.transcripts).get_mut(chat) {
            // An unreadable transcript is reported by adding nothing later.
            let _ = transcript.refresh();
        }
    }

    /// Records the submission and returns the samples since the previous one.
    fn take_reading(&self, prompt: &Prompt) -> Option<Vec<Sample>> {
        let mut log = lock(&self.log);
        let previous = log.last_prompts.get(&prompt.chat).copied();
        let latest = previous.map_or(prompt.at, |p| p.max(prompt.at));
        log.last_prompts.insert(prompt.chat.clone(), latest);
        let since = log.tracking_since?;
        let after = previous.unwrap_or(since);
        let samples: Vec<Sample> = log
            .samples
            .iter()
            .filter(|s| s.at > after && s.at <= prompt.at)
            .cloned()
            .collect();
        (!samples.is_empty()).then_some(samples)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A Block that contains a sampled line.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Candidate {
    /// Index into the known chats; the target chat is 0.
    chat: usize,
    entry: usize,
    message: u32,
    unit: usize,
}

impl Candidate {
    const TARGET: usize = 0;

    fn same_block(&self, other: &Self) -> bool {
        self.chat == other.chat && self.entry == other.entry
    }
}

#[derive(Debug)]
enum Match {
    /// A Block of the target chat.
    Block(Candidate),
    /// Something other than the target chat's Blocks.
    Elsewhere,
    /// Several Blocks fit and the neighbouring lines did not settle it.
    Unclear(Vec<Candidate>),
}

/// Every Block with a certain line in it.
#[derive(Default)]
struct Places {
    /// How many of the chats have been searched.
    searched: usize,
    list: Vec<Candidate>,
    blocks: HashSet<(usize, usize)>,
    messages: HashSet<(usize, u32)>,
    chats: HashSet<usize>,
}

/// Searches each chat for each distinct line once.
struct Finder<'a> {
    chats: &'a [&'a Transcript],
    places: HashMap<&'a str, Places>,
}

impl<'a> Finder<'a> {
    fn new(chats: &'a [&'a Transcript]) -> Self {
        Self {
            chats,
            places: HashMap::new(),
        }
    }

    /// The places of `line` in at least the first `chats` chats.
    fn places(&mut self, line: &'a str, chats: usize) -> &Places {
        let places = self.places.entry(line).or_default();
        while places.searched < chats {
            let chat = places.searched;
            for candidate in candidates(line, chat, self.chats[chat]) {
                places.blocks.insert((chat, candidate.entry));
                places.messages.insert((chat, candidate.message));
                places.chats.insert(chat);
                places.list.push(candidate);
            }
            places.searched += 1;
        }
        places
    }

    fn resolve(&mut self, samples: &'a [Sample], index: usize) -> Match {
        let line = &samples[index].line;
        // Most lines on screen are in no chat; do not search the others for them.
        if self.places(line, Candidate::TARGET + 1).list.is_empty() {
            return Match::Elsewhere;
        }
        let all = self.chats.len();
        let mut left = self.places(line, all).list.clone();
        // A neighbour in the same Block says more than a closer one that is only
        // in the same message or chat.
        let rules: [fn(&Places, &Candidate) -> bool; 3] = [
            |near, c| near.blocks.contains(&(c.chat, c.entry)),
            |near, c| near.messages.contains(&(c.chat, c.message)),
            |near, c| near.chats.contains(&c.chat),
        ];
        for rule in rules {
            for neighbour in neighbours(samples, index) {
                if left.len() == 1 {
                    break;
                }
                let near = self.places(neighbour, all);
                let kept: Vec<Candidate> = left.iter().filter(|c| rule(near, c)).copied().collect();
                if !kept.is_empty() {
                    left = kept;
                }
            }
        }
        match left[..] {
            [only] if only.chat == Candidate::TARGET => Match::Block(only),
            [_] => Match::Elsewhere,
            _ => Match::Unclear(left),
        }
    }
}

fn candidates(line: &str, chat: usize, transcript: &Transcript) -> Vec<Candidate> {
    let find = |text: &str| {
        let text = normalize(text);
        let Some(line) = Line::new(&text) else {
            return Vec::new();
        };
        let entries = transcript.entries().iter().enumerate();
        entries
            .filter_map(|(entry, e)| {
                Some(Candidate {
                    chat,
                    entry,
                    message: e.message,
                    unit: e.block.find(&line)?,
                })
            })
            .collect()
    };
    let whole = find(line);
    if whole.is_empty() {
        find(without_gutter(line))
    } else {
        whole
    }
}

/// The nearest different lines read in the same window, closest first.
fn neighbours(samples: &[Sample], index: usize) -> Vec<&str> {
    const NEAR: Duration = Duration::from_secs(15);
    const MOST: usize = 6;
    let here = &samples[index];
    let distance = |s: &Sample| s.at.abs_diff(here.at);
    let before = samples[..index]
        .iter()
        .rev()
        .take_while(|s| distance(s) <= NEAR);
    let after = samples[index + 1..]
        .iter()
        .take_while(|s| distance(s) <= NEAR);
    let mut near: Vec<(Duration, &str)> = before
        .chain(after)
        .filter(|s| s.window == here.window && s.line != here.line)
        .map(|s| (distance(s), s.line.as_str()))
        .collect();
    near.sort_by_key(|(distance, _)| *distance);
    let mut lines: Vec<&str> = Vec::new();
    for (_, line) in near {
        if lines.len() < MOST && !lines.contains(&line) {
            lines.push(line);
        }
    }
    lines
}

/// Longest pause between samples that still counts as reading.
const LONGEST_PAUSE: Duration = Duration::from_secs(1);

/// Marks looks that left what the user was reading for a moment. Webcam gaze
/// wobbles by several lines, so one or two looks at a neighbouring Block are
/// more likely an error than reading. Three in a row are reading.
///
/// Finds the steadiest path of the gaze through the Blocks: the one with the
/// fewest looks that are off it and the fewest moves between Blocks.
fn strays(samples: &[Sample], matches: &[Match]) -> Vec<bool> {
    /// Two looks elsewhere cost less than going there and back, three cost more.
    const STRAY: u32 = 4;
    const MOVE: u32 = 5;
    // What the user may be reading: a Block, or something outside the chat.
    let mut places: Vec<Option<Candidate>> = vec![None];
    for found in matches {
        if let Match::Block(block) = found
            && !places.iter().flatten().any(|p| p.same_block(block))
        {
            places.push(Some(*block));
        }
    }
    let cost = |found: &Match, place: &Option<Candidate>| match (found, place) {
        (Match::Block(found), Some(place)) if found.same_block(place) => 0,
        (Match::Unclear(found), Some(place)) if found.iter().any(|f| f.same_block(place)) => 0,
        (Match::Elsewhere | Match::Unclear(_), None) => 0,
        // When in doubt, the user was reading the chat.
        (Match::Block(_), None) => STRAY + 1,
        _ => STRAY,
    };

    // The cheapest path that ends in each place, extended look by look.
    let mut totals = vec![0; places.len()];
    let mut came_from: Vec<Vec<usize>> = Vec::with_capacity(matches.len());
    for (index, found) in matches.iter().enumerate() {
        // A pause or another window: what was read before says nothing now.
        let fresh = index.checked_sub(1).is_none_or(|previous| {
            let (before, now) = (&samples[previous], &samples[index]);
            before.window != now.window || now.at.saturating_sub(before.at) > LONGEST_PAUSE
        });
        let step = if fresh { 0 } else { MOVE };
        let best = (0..totals.len()).min_by_key(|&p| totals[p]).unwrap_or(0);
        let from: Vec<usize> = (0..totals.len())
            .map(|place| {
                if totals[place] <= totals[best] + step {
                    place
                } else {
                    best
                }
            })
            .collect();
        totals = from
            .iter()
            .zip(&places)
            .enumerate()
            .map(|(place, (&from, at))| {
                let moved = if from == place { 0 } else { step };
                totals[from] + moved + cost(found, at)
            })
            .collect();
        came_from.push(from);
    }

    let mut place = (0..totals.len()).min_by_key(|&p| totals[p]).unwrap_or(0);
    let mut strays = vec![false; matches.len()];
    for index in (0..matches.len()).rev() {
        strays[index] = cost(&matches[index], &places[place]) > 0;
        place = came_from[index][place];
    }
    strays
}

/// Turns samples into one observation per Block of the first chat, in the order
/// the Blocks were first read.
fn observe(samples: &[Sample], chats: &[&Transcript]) -> Vec<Observation> {
    struct Visit {
        candidate: Candidate,
        dwell: Duration,
        revisits: u32,
        /// Samples per unit, in the order the units were first read.
        units: Vec<(usize, u32)>,
    }

    let mut finder = Finder::new(chats);
    let matches: Vec<Match> = (0..samples.len())
        .map(|index| finder.resolve(samples, index))
        .collect();
    let strays = strays(samples, &matches);
    let mut visits: Vec<Visit> = Vec::new();
    let mut last_block: Option<usize> = None;
    let mut last_sample: Option<&Sample> = None;
    for ((sample, found), stray) in samples.iter().zip(matches).zip(strays) {
        if stray {
            continue;
        }
        let candidate = match found {
            Match::Block(candidate) => candidate,
            Match::Elsewhere => {
                last_sample = None;
                continue;
            }
            Match::Unclear(places) => {
                // Unless it may be the same Block, it is not time spent there.
                let current = last_block.map(|block| visits[block].candidate);
                if !places
                    .iter()
                    .any(|p| current.is_some_and(|c| c.same_block(p)))
                {
                    last_sample = None;
                }
                continue;
            }
        };
        let known = visits
            .iter()
            .position(|v| v.candidate.same_block(&candidate));
        let block = known.unwrap_or_else(|| {
            visits.push(Visit {
                candidate,
                dwell: Duration::ZERO,
                revisits: 0,
                units: Vec::new(),
            });
            visits.len() - 1
        });
        let visit = &mut visits[block];
        if last_block == Some(block) {
            if let Some(last) = last_sample
                && last.epoch == sample.epoch
                && last.window == sample.window
                && sample.at.saturating_sub(last.at) <= LONGEST_PAUSE
            {
                visit.dwell += sample.at.saturating_sub(last.at);
            }
        } else if known.is_some() {
            visit.revisits += 1;
        }
        match visit.units.iter_mut().find(|(u, _)| *u == candidate.unit) {
            Some((_, count)) => *count += 1,
            None => visit.units.push((candidate.unit, 1)),
        }
        last_block = Some(block);
        last_sample = Some(sample);
    }

    visits
        .into_iter()
        .map(|visit| {
            let block = &chats[Candidate::TARGET].entries()[visit.candidate.entry].block;
            let most_read = visit.units.iter().max_by_key(|(_, count)| *count);
            let context = block.unit(most_read.map_or(0, |(unit, _)| *unit));
            Observation {
                content: match &block.heading {
                    Some(heading) => clip(heading, 80),
                    None => clip(block.opening(), 60),
                },
                context: Some(clip(context, 200)),
                dwell: visit.dwell,
                revisits: visit.revisits,
            }
        })
        .collect()
}
