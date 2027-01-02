# What a picker costs without a cfg, when none is set

Commit cfbb0668 against master (daa192d4). `pop_hot` checks for a picker at each poll.

Instructions per operation (cachegrind): x86 wake 143 against 161, spawn 505 against 520. ARM wake 143 against 151, spawn 520 against 533.

Time in the `schedule` benchmark: median of 15 shuffled rounds on GitHub runners. Two runs of master differ by at most 0.7% (1.7% for one task).

| benchmark | AMD EPYC 7763 | AMD EPYC 9V74 | Neoverse-N2 | Neoverse-V3 |
|---|---|---|---|---|
| wake 10000 | -5.4% | -0.5% | +2.1% | +0.2% |
| spawn 1 | +5.9% | 0.0% | -0.9% | 0.0% |
| spawn 100 | +4.9% | +2.3% | +0.3% | 0.0% |
| spawn 1000 | +3.4% | +1.4% | +0.1% | 0.0% |

Without only the check, the times and the instructions are those of master. Two other places for the check were measured:

- the picker beside the queue's head and tail: no better;
- one check for each round of polls, with the poll loop compiled twice (d266b8ad): worse, wakes +4.2% to +12.3%, and more instructions (177 and 546 on x86).

## Measured again, as code layout moves these numbers

Adding a function that the program never calls moved the counts from 161 to 189 per wake. So everything was built again with `codegen-units=1`, 15 shuffled rounds on two Intel (6975P-C, 8573C) and two ARM machines (N2, V3). No AMD machine was among them.

- **The check is 2 more instructions per poll**: 163 against 161 per wake on x86, 153 against 151 on ARM; 4 more for a spawn that is polled once.
- Time against master: spawns -0.6% to +0.5%, wakes -0.9% to +1.8%. (+1.7% for one task on N2 is 1 ns of 58 ns.)
- Code layout alone does more than that: the fix of `Executor::clear`, which adds no instruction to a wake or a spawn, moves the time of a wake by -7.5% to +5.6%.
- With `codegen-units=16` the picker stays within 0.4% of master on Intel and N2.

So the slower spawns on the two AMD machines in the table above may come from code layout as well. That is not proven: they were not measured again. One check for each round stays worse in every build.
