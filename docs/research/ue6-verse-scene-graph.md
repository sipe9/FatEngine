# Research: Unreal Engine 6, Verse and Scene Graph

| | |
|---|---|
| **Date** | 2026-12-01 |
| **Purpose** | Input for the gameplay framework design (D-006, D-013). See [gameplay-architecture.md](gameplay-architecture.md) for what we take from it. |
| **Confidence** | News coverage and Epic's public docs. Epic's own blog posts returned HTTP 403 to automated fetches and were not read directly. |

## Summary
- Epic is moving gameplay programming from Blueprints and the Actor framework to **Verse** (a text language) and **Scene Graph** (a new entity/component framework).
- In June 2026 the plan was gradual: Blueprints and Actors would coexist with Verse in UE6 Early Access and 6.0, then be deprecated over time.
- In November 2026 Epic changed the plan: **UE6 will ship without Blueprints and without the Actor gameplay framework.** The stated reason is that AI is expected to convert UE5 projects to UE6, possibly fully automatically.
- Verse's concurrency is **cooperative and single-threaded today**. Its structured concurrency is about expressing behaviour over game time, not about using more CPU cores. Software transactional memory (STM) for parallel execution is a stated future goal, aimed at distributing one simulation across many servers.

## Timeline

| When | What | Source |
|---|---|---|
| Mar 2023 | Verse ships in Unreal Editor for Fortnite (UEFN). | Ludus article (unsourced claim) |
| Jun 2026 | "Road to UE6" post. Scene Graph is described as a new gameplay framework built from scratch on Verse. Blueprints and Actors are to "coexist in UE6 Early Access and 6.0" and be deprecated later. | Game Developer, Ludus article |
| Nov 2026 | "An update on Blueprints and the path to UE6": Blueprints and the Actor gameplay framework will not be in UE6 at all. | Game Developer, 2026-11-23 |
| End of 2027 | UE6 Early Access target (claimed, unsourced). | Ludus article |

Epic's quoted reasoning (Game Developer):
- AI is expected "to massively help with converting UE5 projects to UE6, if not make that process fully automatic."
- Dropping the old frameworks lets Epic "deliver UE6 on time (or sooner!)".
- UE6 goals: "a new data model, a Verse-first architecture, modularity, and AI operability."
- Secondary sources say Epic used AI to port more than 20,000 Fortnite Blueprints to about 3 million lines of Verse as a prototype. Not verified against Epic's post.
- Existing projects can stay on UE5, which Epic says it will keep supporting during the transition.
- Not confirmed either way: whether any visual scripting will return on top of Verse.

## Verse language: what it actually provides

### Time and concurrency
Source: the Verse book, chapter 14.

- Every expression is either **immediate** (finishes in the current update) or **async** (can span updates). Functions that can suspend carry the `<suspends>` effect.
- The model is **cooperative, not preemptive**. There is no thread-creation API, and the docs don't say which thread Verse code runs on.

| Construct | Meaning |
|---|---|
| `sync` | Run arms concurrently, wait for all, return a tuple. |
| `race` | Run arms concurrently, the first to finish wins, the others are **cancelled**. |
| `rush` | Like `race`, but the losers keep running. |
| `branch` | Start a background task, continue immediately. Cancelled when the enclosing scope exits (structured). |
| `spawn` | Start a task that outlives its scope (unstructured). Returns `task(t)`. |
| `defer` | Runs on scope exit, including on cancellation. |

- Cancellation is **cooperative**: it happens only at suspension points (`Sleep`, `Await`, calls to suspending functions). A long loop that never suspends can't be cancelled.
- `event(t)` is a rendezvous, not a mailbox: a `Signal` with no waiting `Await` is dropped.
- Inside one transaction, time queries return the same value every time, so the transaction sees a consistent view of time.

### Failure and transactions
- Expressions can **fail** as a language construct (`<decides>`, failure contexts). Failure rolls back the side effects made in that context. This replaces many null checks.
- Verse code always runs inside a transaction; the outermost caller into Verse sets its scope.
- AutoRTFM, which Epic described in a 2024 tech blog post (not read directly): compiler instrumentation that gives C++ called from Verse the same rollback. It is single-threaded rollback, a first step toward STM.
- Epic's STM glossary page: "Eventually, Verse will feature STM because it unlocks performance gains for large distributed simulations." **STM is not available today.**

## Scene Graph
Source: UEFN docs. Scene Graph is marked **Beta** there.

- **Entities** form a hierarchy. An ancestor controls the lifetime of everything nested under it, so destroying a parent destroys its children.
- **Components** attach to entities. **At most one component of each type per entity**, and this includes subclasses.
- **Prefabs** are reusable across projects and support per-instance overrides.
- Custom components are written in Verse, with lifecycle hooks in this order: `Initialized` → `AddedToScene` → `BeginSimulation` → `EndSimulation` → `RemovingFromScene` → `Uninitializing`.
- `OnSimulate()<suspends>` is the place for long-running component behaviour. "Suspensions will be automatically canceled when the component is disposed or the game ends."
- Components also get per-frame pre-physics and post-physics tick events.
- Queries start from an entity: `FindDescendantEntitiesWithComponent`, `FindAncestorEntitiesWithComponent`, `GetComponent[T]`, `GetSimulationEntity[]`, and overlap/sweep queries. The docs warn that repeated lookups up and down the tree "can be expensive."
- Component logic runs in edit mode as well as play mode.
- The pages read don't mention networking, replication or threading.

**Reading:** Scene Graph is an **authoring and object model**, close to a Unity GameObject or Godot node tree with typed components. It is not a data-oriented archetype ECS like Unreal's Mass, Unity DOTS, Bevy or flecs.

## Parallelism elsewhere (for comparison)
- **Archetype ECS with declared access** (Bevy, flecs, Unity DOTS, Unreal Mass): systems declare which components they read or write, and the scheduler runs systems that don't conflict in parallel. Structural changes such as spawning or adding components are deferred to command buffers and applied at sync points. An arXiv survey of Flecs, Specs and Bevy finds none of them allow adding components concurrently. Flecs runs systems against a read-only world and queues structural changes.
- **Roblox Parallel Luau** (from general knowledge, not checked this session): scripts run in parallel against read-only engine state, and writes happen in a serial phase. It is a practical way to parallelize scripting without STM.
- **Rust:** the borrow checker plus ECS access declarations give data-race freedom at compile time, which is the guarantee Epic wants STM to provide at runtime for Verse.

## What the linked article got wrong or left out
The starting point was [ludusengine.com/blog/verse-unreal-engine-what-you-need-to-know](https://ludusengine.com/blog/verse-unreal-engine-what-you-need-to-know), dated 2026-07-15. It was written by a vendor of AI tools for Unreal, and most of its dates and claims about Epic have no source. It came out before the November reversal and says "Blueprints stay fully supported into UE6," which is no longer Epic's plan. It doesn't cover the concurrency constructs, effects or Scene Graph API.

## Sources
- [Game Developer: Epic no longer plans to include Blueprints in UE6](https://www.gamedeveloper.com/programming/unreal-engine-6-to-remove-blueprints-and-actor-gameplay-framework-from-the-beginning) (2026-11-23)
- Epic primary post, not read (403): https://www.unrealengine.com/news/an-update-on-blueprints-and-the-path-to-ue6
- [GameDev.net: An update on Blueprints and the path to UE6](https://gamedev.net/news/7264-an-update-on-blueprints-and-the-path-to-ue6/) (not read, 403)
- [Verse book: Concurrency](https://verselang.github.io/book/14_concurrency)
- [Epic: Software transactional memory (glossary)](https://dev.epicgames.com/documentation/fortnite/stm)
- [Epic: Scene Graph in UEFN](https://dev.epicgames.com/documentation/en-us/fortnite/scene-graph-in-unreal-editor-for-fortnite)
- [Epic: Working with entities and components](https://dev.epicgames.com/documentation/fortnite/working-with-entities-and-components-in-unreal-editor-for-fortnite)
- [Epic: Creating your own component using Verse](https://dev.epicgames.com/documentation/fortnite/creating-your-own-component-using-verse-in-unreal-editor-for-fortnite)
- [Epic tech blog: Bringing Verse transactional memory semantics to C++](https://www.unrealengine.com/tech-blog/bringing-verse-transactional-memory-semantics-to-c) (not read, 403)
- [arXiv 2508.15264: Concurrency in the Entity-Component-System pattern](https://arxiv.org/abs/2508.15264)
- [Ludus AI: Verse in Unreal Engine](https://ludusengine.com/blog/verse-unreal-engine-what-you-need-to-know) (vendor post, mostly unsourced)
