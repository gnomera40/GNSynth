const general = [
  "Welcome back, {name}!", "Happy singing, {name}!", "Ready to sing, {name}?",
  "Let's make some music, {name}!", "Great to have you back, {name}!",
  "Enjoy your session, {name}!", "Ready when you are, {name}.",
  "The stage is yours, {name}!", "Sing your heart out, {name}!", "Let the music begin, {name}!",
];

const byTime = [
  ["Early bird singing, {name}?", "Rise and sing, {name}!", "Starting the day with music, {name}?", "A little music before sunrise, {name}?", "You're up early, {name}!"],
  ["Good morning, {name}!", "Start your morning with a song, {name}!", "It's a beautiful morning to sing, {name}.", "Morning melodies, {name}?", "Time for a morning jam, {name}!"],
  ["Good afternoon, {name}!", "Afternoon jam, {name}?", "Taking a musical break, {name}?", "Brighten your afternoon with music, {name}.", "Ready for an afternoon session, {name}?"],
  ["Good evening, {name}!", "Evening melodies, {name}?", "Unwind with some music, {name}.", "It's a lovely evening to sing, {name}.", "Ending the day on a good note, {name}?"],
  ["Nighttime jam, {name}?", "A little music before bed, {name}?", "Enjoy your evening session, {name}!", "The night is yours, {name}!", "One more song, {name}?"],
  ["Midnight melodies, {name}?", "Still singing, {name}?", "Can't sleep, {name}?", "Late-night concert, {name}?", "The neighbors might be sleeping, {name}."],
];

const holidays: Record<string, string[]> = {
  "12-25": ["Merry Christmas, {name}!", "Ready for some Christmas carols, {name}?"],
  "01-01": ["Happy New Year, {name}!", "New year, new melodies, {name}!"],
  "02-14": ["Happy Valentine's Day, {name}! Sing something sweet."],
  "10-31": ["Happy Halloween, {name}!"],
};

function monthDay(date: Date) {
  return `${String(date.getMonth() + 1).padStart(2, "0")}-${String(date.getDate()).padStart(2, "0")}`;
}

function easterSunday(year: number) {
  // Gregorian computus (Anonymous Gregorian algorithm).
  const goldenNumber = year % 19;
  const century = Math.floor(year / 100);
  const yearOfCentury = year % 100;
  const leapCenturies = Math.floor(century / 4);
  const correction = Math.floor((century + 8) / 25);
  const epact = (19 * goldenNumber + century - leapCenturies - Math.floor((century - correction + 1) / 3) + 15) % 30;
  const weekday = (32 + 2 * (century % 4) + 2 * Math.floor(yearOfCentury / 4) - epact - yearOfCentury % 4) % 7;
  const adjustment = Math.floor((goldenNumber + 11 * epact + 22 * weekday) / 451);
  const ordinal = epact + weekday - 7 * adjustment + 114;
  return new Date(year, Math.floor(ordinal / 31) - 1, ordinal % 31 + 1);
}

export function chooseGreeting(name: string, date: Date, random = Math.random) {
  const today = monthDay(date);
  const special = [...(holidays[today] ?? [])];
  if (today === monthDay(easterSunday(date.getFullYear()))) special.push("Happy Easter, {name}!");

  const hour = date.getHours();
  const time = hour < 4 ? 5 : hour < 6 ? 0 : hour < 12 ? 1 : hour < 17 ? 2 : hour < 20 ? 3 : 4;
  const greetings = special.length ? special : [
    ...byTime[time], ...general,
    ...(date.getDay() === 0 || date.getDay() === 6 ? ["Weekend jam, {name}?"] : []),
  ];
  return greetings[Math.floor(random() * greetings.length)].replace("{name}", () => name);
}
