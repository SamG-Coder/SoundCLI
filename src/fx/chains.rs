//! Ready-made chains. Use one by its name, or copy its steps and change them.

pub struct Chain {
    pub name: &'static str,
    pub about: &'static str,
    pub steps: &'static str,
}
pub const CHAINS: &[Chain] = &[
    Chain {
        name: "vocal-lead",
        about: "Clear, present lead voice for a song",
        steps: "high-pass freq=90 slope=18 | deplosive | bell freq=300 gain=-2 q=1.1 | compressor ratio=3 attack=6 low-cut=120 | de-esser | bell freq=3500 gain=1.5 q=0.8 | high-shelf freq=10000 gain=2.5 | compressor ratio=2 attack=25",
    },
    Chain {
        name: "vocal-backing",
        about: "Backing voices that stay behind the lead",
        steps: "high-pass freq=160 slope=18 | compressor ratio=4 attack=4 | de-esser threshold=-17 | bell freq=2800 gain=-2.5 q=0.8 | high-shelf freq=9000 gain=1.5 | width amount=1.3",
    },
    Chain {
        name: "speech",
        about: "Podcast and narration, even and close",
        steps: "high-pass freq=75 slope=24 | deplosive | denoise amount=8 | leveler | bell freq=250 gain=-1.5 q=1 | compressor ratio=3 attack=5 | de-esser | bell freq=4000 gain=1.5 q=0.7",
    },
    Chain {
        name: "drum-bus",
        about: "Glue and weight for a whole drum kit",
        steps: "compressor ratio=3 attack=20 release=90 low-cut=80 mix=0.6 | saturate kind=tape drive=2 | low-shelf freq=80 gain=1 | high-shelf freq=9000 gain=1.5",
    },
    Chain {
        name: "bass-solid",
        about: "Even bass that is heard on small loudspeakers",
        steps: "compressor ratio=4 attack=15 release=120 | saturate kind=tube drive=4 mix=0.45 | bell freq=250 gain=-2 q=0.9 | mono-bass freq=160",
    },
    Chain {
        name: "guitar-crunch",
        about: "Rhythm guitar through a driven amplifier",
        steps: "amp drive=22 middle=2 treble=1 | high-pass freq=95 | compressor ratio=2 attack=20",
    },
    Chain {
        name: "warm",
        about: "Softer top and a fuller body for anything harsh",
        steps: "saturate kind=tape drive=4 | tilt gain=-1.5 pivot=900 | bell freq=3200 gain=-1.5 q=0.8",
    },
    Chain {
        name: "lofi",
        about: "Worn tape and old sampler",
        steps: "high-pass freq=90 | low-pass freq=4800 slope=12 | bitcrush bits=11 rate=22000 mix=0.6 | saturate kind=tape drive=7 | vibrato time=2.1 depth=7",
    },
    Chain {
        name: "telephone",
        about: "Narrow band as through a telephone",
        steps: "band-pass freq=1100 q=0.7 | high-pass freq=350 slope=24 | low-pass freq=3200 slope=24 | saturate kind=hard drive=5 | width amount=0",
    },
    Chain {
        name: "radio",
        about: "Small old radio",
        steps: "high-pass freq=220 slope=18 | low-pass freq=4500 slope=18 | bell freq=1600 gain=4 q=1 | saturate kind=tube drive=8 | width amount=0",
    },
    Chain { name: "underwater", about: "Muffled, slowly moving", steps: "low-pass freq=600 slope=24 | chorus depth=6 time=3 mix=0.5 | reverb kind=dark mix=0.35" },
    Chain {
        name: "megaphone",
        about: "Loud and thin",
        steps: "high-pass freq=500 slope=24 | low-pass freq=4000 slope=24 | saturate kind=fuzz drive=6 | bell freq=1800 gain=5 q=1.5",
    },
    Chain { name: "robot", about: "Voice held on one chord", steps: "vocoder notes=\"A2 E3 A3\" bands=22 | compressor ratio=3" },
    Chain {
        name: "dream",
        about: "Wide and distant",
        steps: "chorus depth=3 time=2.6 mix=0.45 | delay time=0.42 feedback=0.45 mix=0.25 | reverb kind=hall decay=5 mix=0.45",
    },
    Chain { name: "slap", about: "One short echo as on early rock records", steps: "delay time=0.115 feedback=0.05 mix=0.28 high-cut=4200" },
    Chain {
        name: "master-gentle",
        about: "Light finish that keeps the dynamics",
        steps: "high-pass freq=25 slope=12 | compressor ratio=1.6 attack=40 low-cut=90 range=3 | high-shelf freq=11000 gain=0.8 | mono-bass freq=100",
    },
    Chain {
        name: "master-loud",
        about: "Dense finish for modern pop and electronic music",
        steps: "high-pass freq=28 slope=18 | multiband ratio=2 | saturate kind=tape drive=1 mix=0.5 | bell freq=280 gain=-1 q=0.8 | high-shelf freq=10000 gain=1.2 | mono-bass freq=120",
    },
];
