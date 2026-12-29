#!/usr/bin/env python3
"""Replay herder's real wakes with gathered item letters (channel/gather.rs).

Reads the topic files (JSON Lines) and the wake lines herder wrote in them,
and counts per member how many wakes there were and how many there would be
if letters about shared items waited GATHER minutes for each other. Old lines
carry no `about`; the item is read from the letter text that herder writes.
A turn that ran anyway would take gathered letters earlier, which this replay
does not know: the "after" count is an upper bound.

    python3 -I scripts/replay-item-news.py ~/.local/state/agent-herder/channels/topics \
        --since 2026-12-28 --until 2026-12-30
"""
import argparse
import collections
import datetime
import glob
import json
import os
import re

GATHER_MS = 10 * 60_000
PATTERNS = [
    (re.compile(r'^Shared list "[^"]*", item (\S+) is for you'), True),
    (re.compile(r'^Shared list "[^"]*", item (\S+) was put off until .* and is due'), True),
    (re.compile(r'^Shared list "[^"]*", item (\S+): no word for a day'), False),
    (re.compile(r'^Shared list "[^"]*", item (\S+): \S+ says that you are doing'), False),
    (re.compile(r'^Shared list "[^"]*": \S+ closed the item (\S+) that you filed'), False),
    (re.compile(r'^You follow "([^"]+)" in the shared list "[^"]*": it is open again'), True),
    (re.compile(r'^You follow "([^"]+)" in the shared list "[^"]*"'), False),
    (re.compile(r'^Your item (\S+) in the shared list'), False),
]


def ms(at):
    try:
        return int(datetime.datetime.fromisoformat(at.replace('Z', '+00:00')).timestamp() * 1000)
    except (AttributeError, ValueError):
        return None


def about(post):
    if post.get('tag') == 'question':
        return None
    if isinstance(post.get('about'), dict):
        return post['about'].get('item', '').strip().lower(), bool(post['about'].get('open'))
    for pattern, open_ in PATTERNS:
        found = pattern.match(post.get('text') or '')
        if found:
            return found.group(1).strip().lower(), open_
    return None


def read_topic(path):
    posts, wakes, states = {}, [], collections.defaultdict(list)
    seq = 0
    for raw in open(path, encoding='utf-8', errors='replace'):
        try:
            line = json.loads(raw)
        except ValueError:
            continue
        if not isinstance(line, dict):
            continue
        kind = line.get('type', 'post')
        if kind == 'post':
            if 'from' not in line or 'text' not in line:
                continue
            seq += 1
            posts[seq] = line
        elif kind == 'wake' and not line.get('failed'):
            wakes.append(line)
        elif kind == 'task' and line.get('state') and line.get('id'):
            states[line['id'].strip().lower()].append((ms(line.get('at')) or 0, line['state']))
    return posts, wakes, states


def runs_at(states, item, at_ms):
    known = [state for when, state in states.get(item, []) if when <= at_ms]
    return bool(known) and known[-1] == 'active'


def replay(path, since_ms, until_ms):
    posts, wakes, states = read_topic(path)
    by_member = collections.defaultdict(list)
    for wake in wakes:
        if since_ms <= wake.get('atMs', 0) < until_ms:
            by_member[wake['from']].append(wake)
    result = {}
    for member, member_wakes in by_member.items():
        member_wakes.sort(key=lambda wake: wake['atMs'])
        before = len(member_wakes)
        after, batch, deadline, up = 0, [], None, 0
        letters_before = letters_after = 0

        def flush(at_ms):
            nonlocal batch
            # Of each item its newest letter, none that offers an item that runs again.
            newest = {}
            for post in batch:
                newest[post[1]] = post
            kept = [p for p in newest.values() if not (p[2] and runs_at(states, p[1], at_ms))]
            batch = []
            return kept

        for wake in member_wakes:
            at_ms, up_to = wake['atMs'], wake.get('upTo', 0)
            if deadline is not None and at_ms >= deadline:
                kept = flush(deadline)
                letters_after += len(kept)
                after += 1 if kept else 0
                deadline = None
            new = [posts[s] for s in range(up + 1, up_to + 1) if s in posts and member in (posts[s].get('to') or [])]
            up = max(up, up_to)
            if not new:
                after += 1
                continue
            letters_before += len(new)
            items = [(ms(p.get('at')) or at_ms,) + about(p) for p in new if about(p)]
            if len(items) == len(new):
                batch.extend(items)
                first = min(item[0] for item in batch)
                deadline = first + GATHER_MS
                continue
            # Something that cannot wait wakes now and takes the waiting along.
            batch.extend(items)
            letters_after += len(new) - len(items) + len(flush(at_ms))
            deadline = None
            after += 1
        if deadline is not None:
            kept = flush(deadline)
            letters_after += len(kept)
            after += 1 if kept else 0
        result[member] = (before, after, letters_before, letters_after)
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('topics')
    parser.add_argument('--since', default='2026-12-28')
    parser.add_argument('--until', default='2026-12-30')
    args = parser.parse_args()
    since_ms, until_ms = ms(args.since + 'T00:00:00Z'), ms(args.until + 'T00:00:00Z')
    total = collections.Counter()
    members = collections.Counter()
    for path in sorted(glob.glob(os.path.join(args.topics, '*.jsonl'))):
        for member, (before, after, lb, la) in replay(path, since_ms, until_ms).items():
            total.update(before=before, after=after, letters_before=lb, letters_after=la)
            members[member] += before - after
            if before != after:
                print(f'{os.path.basename(path)[:-6]:24} {member:40} wakes {before:4} -> {after:4}')
    print(json.dumps(dict(total), sort_keys=True))
    print('fewest wakes:', members.most_common(5))


if __name__ == '__main__':
    main()
