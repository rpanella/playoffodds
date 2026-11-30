import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { PAGES, parseCondition, parseScenarioPage } from '../lib/playoffstatus';

// Pages as captured on Sun Nov 29 2026, 8:45 pm ET.
const fixture = (name: string) => parseScenarioPage(readFileSync(new URL(`./fixtures/playoffstatus-${name}.html`, import.meta.url), 'utf8'));

describe('PAGES', () => {
  it('lists a clinch and an elimination page for each of the 32 teams', () => {
    expect(PAGES).toHaveLength(64);
    expect(new Set(PAGES.map((p) => p.url)).size).toBe(64);
    expect(PAGES.map((p) => p.url)).toContain('https://www.playoffstatus.com/nfl/forty-ninerseliminate.html');
  });
});

describe('parseScenarioPage', () => {
  it('reads the header of an elimination page', () => {
    const page = fixture('cardinalseliminate');
    expect(page).toMatchObject({ team: 'Cardinals', kind: 'eliminate', asOf: 'Sun Nov 29 4:30 pm', week: 12, weeks: 18, gamesConsidered: 5, gamesWeeks: [12], warnings: [] });
    expect(page.description).toContain('The list may not contain all possible combinations.');
  });

  // Captured Mon Nov 30 2026, 12:55 am ET, after Sunday night's game: Monday night's game and week 13.
  it('reads games considered from two weeks', () => {
    const page = fixture('buccaneerseliminate-w13');
    expect(page).toMatchObject({ asOf: 'Sun Nov 29 11:30 pm', week: 12, gamesConsidered: 15, gamesWeeks: [12, 13], warnings: [] });
  });

  it('reads a range of cases told apart by tiebreak games', () => {
    const page = fixture('buccaneerseliminate-w13');
    expect(page.withTies[0].cases.find((c) => c.number === 15)).toEqual({
      number: 15,
      last: 17,
      conditions: [
        { raw: 'Lions beat the Falcons', team: 'Lions', verb: 'beat', opponent: 'Falcons' },
        { raw: 'Packers beat the Saints', team: 'Packers', verb: 'beat', opponent: 'Saints' },
        { raw: 'Seahawks tie the Cowboys', team: 'Seahawks', verb: 'tie', opponent: 'Cowboys' },
        { raw: 'Bears beat the Jaguars', team: 'Bears', verb: 'beat', opponent: 'Jaguars' },
      ],
      tiebreak: {
        raw: 'SOV/SOS TB(s) requiring 2 - 3 game outcomes using the following 3 games - Broncos/Dolphins, Pats/Bills, and Steelers/Texans',
        outcomes: { min: 2, max: 3 },
        games: ['Broncos/Dolphins', 'Pats/Bills', 'Steelers/Texans'],
      },
    });
    expect(page.withTies[1].cases.find((c) => c.number === 41)?.tiebreak).toMatchObject({ outcomes: { min: 2, max: 2 }, games: ['Rams/Chiefs', 'Broncos/Dolphins'] });
    expect(page.withTies[0].cases.find((c) => c.number === 14)).not.toHaveProperty('last');
  });

  it('reads each spot with its label and state', () => {
    const page = fixture('cardinalseliminate');
    expect(page.withTies.map((s) => [s.number, s.label, s.state])).toEqual([
      [1, 'First Round Bye', 'cannot_win'],
      [2, 'First Round Home Field Advantage', 'cannot_win'],
      [3, 'First Round Home Field Advantage', 'cannot_win'],
      [4, 'First Round Home Field Advantage', 'cannot_win'],
      [5, null, 'cases'],
      [6, null, 'cases'],
      [7, null, 'no_cases'],
    ]);
    expect(page.withTies[0].text).toBe('The Cardinals cannot win this spot');
    expect(page.withTies[6].text).toBe('No elimination cases were found for this spot');
  });

  it('reads cases as ordered conditions, with and without tie outcomes', () => {
    const page = fixture('cardinalseliminate');
    expect(page.withTies[4].cases).toEqual([
      { number: 1, conditions: [{ raw: 'Cardinals lose to the Commanders', team: 'Cardinals', verb: 'lose to', opponent: 'Commanders' }] },
    ]);
    expect(page.withTies[5].cases).toEqual([
      {
        number: 1,
        conditions: [
          { raw: 'Cardinals lose to the Commanders', team: 'Cardinals', verb: 'lose to', opponent: 'Commanders' },
          { raw: 'Seahawks beat or tie the Forty-Niners', team: 'Seahawks', verb: 'beat or tie', opponent: 'Forty-Niners' },
        ],
      },
    ]);
    expect(page.withoutTies[5].cases[0].conditions[1]).toEqual({ raw: 'Seahawks beat the Forty-Niners', team: 'Seahawks', verb: 'beat', opponent: 'Forty-Niners' });
  });

  it('keeps a case that needs a tie, only in the list with ties', () => {
    const page = fixture('buccaneerseliminate');
    const verbs = (spots: typeof page.withTies) => spots.flatMap((s) => s.cases.flatMap((c) => c.conditions.map((x) => x.verb)));
    expect(page.warnings).toEqual([]);
    expect(page.withTies.flatMap((s) => s.cases.flatMap((c) => c.conditions)))
      .toContainEqual({ raw: 'Buccaneers tie the Panthers', team: 'Buccaneers', verb: 'tie', opponent: 'Panthers' });
    expect(verbs(page.withoutTies).every((v) => v === 'beat' || v === 'lose to')).toBe(true);
    expect(page.withTies.flatMap((s) => s.cases).length).toBeGreaterThan(page.withoutTies.flatMap((s) => s.cases).length);
  });

  it('reads a clinch page with no cases', () => {
    const page = fixture('lionsclinch');
    expect(page).toMatchObject({ team: 'Lions', kind: 'clinch', week: 12, gamesConsidered: 5, warnings: [] });
    expect(page.withTies.map((s) => s.state)).toEqual(Array(7).fill('no_cases'));
    expect(page.withoutTies).toHaveLength(7);
  });

  it('keeps unrecognized wording as raw text with a warning', () => {
    const html = `<div class="datetime">Mon Nov 30 9:00 am</div><h2 class="wkinfo">NFL - Week 13 of 18</h2>
      <h1>Lions Playoff Spot Clinching Options</h1>
      <div class="description"><p>A total of 16 games from week 13 were considered.</p></div>
      <div id="hasties">
        <h3>Spot #1 - First Round Bye</h3><p>The Lions did something new with this spot</p>
        <h3>Spot #2</h3><p>Case 1<br>Lions beat the Bears, and<br>Packers forfeit to the Vikings<br></p>
        <h3>Something else</h3>
      </div><div id="noties" style="display: none"></div><footer></footer>`;
    const page = parseScenarioPage(html);
    expect(page.withTies[0]).toMatchObject({ state: 'unknown', text: 'The Lions did something new with this spot' });
    expect(page.withTies[1].cases[0].conditions).toEqual([
      { raw: 'Lions beat the Bears', team: 'Lions', verb: 'beat', opponent: 'Bears' },
      { raw: 'Packers forfeit to the Vikings', team: null, verb: null, opponent: null },
    ]);
    expect(page.warnings).toEqual([
      'with ties spot 1: unrecognized statement "The Lions did something new with this spot"',
      'with ties spot 2 case 1: unrecognized condition "Packers forfeit to the Vikings"',
      'with ties: unrecognized heading "Something else"',
      'with ties: spots are 1,2, expected 1 to 7',
    ]);
  });
});

describe('parseCondition', () => {
  it.each([
    ['Chargers lose to or tie the Patriots, and', 'Chargers', 'lose to or tie', 'Patriots'],
    ['Forty-Niners beat or tie the Seahawks', 'Forty-Niners', 'beat or tie', 'Seahawks'],
    ['Buccaneers tie the Panthers', 'Buccaneers', 'tie', 'Panthers'],
  ])('%s', (line, team, verb, opponent) => {
    expect(parseCondition(line)).toMatchObject({ team, verb, opponent });
  });
});
