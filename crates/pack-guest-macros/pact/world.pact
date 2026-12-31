package my:pack

interface runtime {
    log: func(msg: string)
    get-time: func() -> u64
}

interface counter {
    add: func(count: s64, by: s64) -> s64
}

world my-actor {
    import my:pack/runtime
    export my:pack/counter
}
