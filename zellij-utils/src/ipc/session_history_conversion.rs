use crate::{
    client_server_contract::client_server_contract::{
        session_arrival::Arrival as ProtoArrival, BackArrival as ProtoBackArrival,
        ForwardArrival as ProtoForwardArrival, SessionArrival as ProtoSessionArrival,
        SessionHistory as ProtoSessionHistory, SwitchArrival as ProtoSwitchArrival,
        SwitchContext as ProtoSwitchContext, ToggleArrival as ProtoToggleArrival,
    },
    errors::prelude::*,
    session_history::{SessionArrival, SessionHistory, SwitchContext},
};

impl From<SessionHistory> for ProtoSessionHistory {
    fn from(history: SessionHistory) -> Self {
        ProtoSessionHistory {
            back: history.back,
            forward: history.forward,
            last: history.last,
        }
    }
}

impl From<ProtoSessionHistory> for SessionHistory {
    fn from(history: ProtoSessionHistory) -> Self {
        SessionHistory {
            back: history.back,
            forward: history.forward,
            last: history.last,
        }
    }
}

impl From<SessionArrival> for ProtoSessionArrival {
    fn from(arrival: SessionArrival) -> Self {
        let arrival = match arrival {
            SessionArrival::Switch => ProtoArrival::Switch(ProtoSwitchArrival {}),
            SessionArrival::Toggle => ProtoArrival::Toggle(ProtoToggleArrival {}),
            SessionArrival::Back => ProtoArrival::Back(ProtoBackArrival {}),
            SessionArrival::Forward => ProtoArrival::Forward(ProtoForwardArrival {}),
        };
        ProtoSessionArrival {
            arrival: Some(arrival),
        }
    }
}

impl TryFrom<ProtoSessionArrival> for SessionArrival {
    type Error = anyhow::Error;
    fn try_from(arrival: ProtoSessionArrival) -> Result<Self> {
        Ok(
            match arrival
                .arrival
                .ok_or_else(|| anyhow!("SessionArrival missing arrival"))?
            {
                ProtoArrival::Switch(_) => SessionArrival::Switch,
                ProtoArrival::Toggle(_) => SessionArrival::Toggle,
                ProtoArrival::Back(_) => SessionArrival::Back,
                ProtoArrival::Forward(_) => SessionArrival::Forward,
                ProtoArrival::Attention(_) => {
                    return Err(anyhow!("Attention arrivals are not supported"))
                },
            },
        )
    }
}

impl From<SwitchContext> for ProtoSwitchContext {
    fn from(context: SwitchContext) -> Self {
        ProtoSwitchContext {
            history: Some(context.history.into()),
            arrival: context.arrival.map(|a| a.into()),
            from_session: context.from_session,
            startup_card: None,
            disconnect_others: context.disconnect_others,
        }
    }
}

impl TryFrom<ProtoSwitchContext> for SwitchContext {
    type Error = anyhow::Error;
    fn try_from(context: ProtoSwitchContext) -> Result<Self> {
        Ok(SwitchContext {
            history: context.history.map(|h| h.into()).unwrap_or_default(),
            arrival: context.arrival.map(|a| a.try_into()).transpose()?,
            from_session: context.from_session,
            disconnect_others: context.disconnect_others,
        })
    }
}
