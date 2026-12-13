import { expect, it, vi } from 'vitest';
import { AUDIO_MARK, parsePhoneSession, PhoneMedia } from '../src/main/phone-media.ts';

const playing = `
  Media button session is example.music/Player/1
    package=example.music
    active=true
    state=PlaybackState {state=PLAYING(3), position=5, actions=562}
    metadata: size=3, description=Song, live, Artist, Album
`;

it('parses Android playback, including a comma in the title', () => {
  expect(parsePhoneSession('phone', 'Pixel', playing)).toMatchObject({
    title: 'Song, live', artist: 'Artist', album: 'Album', status: 'Playing', actions: 562,
  });
  expect(parsePhoneSession('phone', 'Pixel', playing.replace('active=true', 'active=false'))).toBeNull();
});

it('shows an app whose sound plays while its session says stopped', () => {
  const stopped = playing.replace('active=true', 'active=false').replace('PLAYING(3)', 'STOPPED(1)');
  const dump = `${stopped}${AUDIO_MARK}\npid 99 io.github.hafijbge.meshdrop\npid 30636 app.morphe.android.youtube\n`;
  expect(parsePhoneSession('phone', 'Pixel', dump)).toMatchObject({
    package: 'app.morphe.android.youtube', status: 'Playing', title: 'Playing in YouTube', artist: 'YouTube',
  });
  expect(parsePhoneSession('phone', 'Pixel', `${stopped}${AUDIO_MARK}\n`)).toBeNull();
  const own = `  package=app.morphe.android.youtube\n    active=false\n    state=PlaybackState {state=1, actions=8192}\n    metadata: size=3, description=Video title | x, Channel, Channel\n${AUDIO_MARK}\npid 5 app.morphe.android.youtube\n`;
  expect(parsePhoneSession('phone', 'Pixel', own)).toMatchObject({ title: 'Video title | x', artist: 'Channel' });
});

it('uses only authorized devices, dispatches media keys and clears state when disabled', async () => {
  const run = vi.fn(async (args: string[]) => {
    if (args[0] === 'devices') return 'List of devices attached\nunknown unauthorized\nphone device model:My_Phone\n';
    if (args.some((a) => a.includes('dumpsys'))) return playing;
    return '';
  });
  const update = vi.fn();
  const media = new PhoneMedia(update, run);
  try {
    media.setEnabled(true);
    await vi.waitFor(() => expect(media.view()).toMatchObject({ device: 'My Phone', status: 'Playing', canNext: true }));
    await media.control('PlayPause');
    expect(run).toHaveBeenCalledWith(['-s', 'phone', 'shell', 'input', 'keyevent', '127']);
    expect(run.mock.calls.every(([args]) => !args.includes('unknown'))).toBe(true);
    await expect(media.control('shell')).rejects.toThrow('Unknown');
    media.setEnabled(false);
    expect(media.view()).toBeNull();
    await expect(media.control('Next')).rejects.toThrow('No phone music');
  } finally {
    media.setEnabled(false);
  }
});

it('keeps separate tablet and phone controls and targets the chosen player', async () => {
  const run = vi.fn(async (args: string[]) => {
    if (args[0] === 'devices') return 'phone device model:TECNO\ntablet device model:Redmi_Pad\n';
    if (args.some((a) => a.includes('dumpsys'))) return args.includes('tablet') ? playing.replace('Song, live', 'Tablet song') : playing;
    return '';
  });
  const media = new PhoneMedia(() => {}, run);
  try {
    media.setEnabled(true);
    await vi.waitFor(() => expect(media.views()).toEqual(expect.arrayContaining([
      expect.objectContaining({ serial: 'phone', title: 'Song, live' }),
      expect.objectContaining({ serial: 'tablet', title: 'Tablet song' }),
    ])));
    await media.control('Next', 'tablet');
    expect(run).toHaveBeenCalledWith(['-s', 'tablet', 'shell', 'input', 'keyevent', '87']);
    await expect(media.control('Next', 'unknown')).rejects.toThrow('No phone music');
  } finally {
    media.setEnabled(false);
  }
});
