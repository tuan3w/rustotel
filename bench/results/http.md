| mode | req/s | server CPU µs/req (all threads) | main thread µs/req | other threads µs/req | p50 ms | p99 ms | spans delivered / expected |
|---|---|---|---|---|---|---|---|
| plain | 10244 (10015..10293) | 97.6 (97.1..99.7) | 97.5 (97.1..99.7) | 0.0 (0.0..0.0) | 0.78 (0.78..0.79) | 0.84 (0.83..0.91) | - |
| stock | 1699 (1582..1715) | 592.5 (587.2..635.1) | 384.8 (380.9..411.5) | 207.2 (205.8..223.9) | 3.03 (3.02..3.24) | 16.18 (15.86..19.58) | 1.000 |
| rustotel | 5212 (5190..5296) | 194.7 (191.4..195.5) | 191.4 (188.3..192.5) | 3.1 (3.0..3.2) | 1.51 (1.50..1.53) | 1.78 (1.65..1.92) | 1.000 |

median (min..max) over 5 reps x 10.0s (+3.0s warm-up), 8 keep-alive connections, 5 child spans/request, activation=explicit; server cores 20-21, client 22, sink 23

overhead vs plain (median):

| mode | extra server CPU µs/req | CPU ratio |
|---|---|---|
| stock | 494.9 | 6.07x |
| rustotel | 97.1 | 1.99x |
