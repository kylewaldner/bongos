use bongos_core::time::Timestamp;

/// What is known about the stored token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TokenFact {
    /// No token is stored.
    #[default]
    Absent,
    /// A token is stored and has not been refused.
    Present,
    /// The service refused the stored token.
    Rejected,
}

/// Which reads a [`Hold`] blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldScope {
    /// Only automatic reads (background refreshes).
    Automatic,
    /// Automatic reads and reads the user asked for.
    All,
}

/// A pause after a rate limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hold {
    /// When the hold ends; `None` holds until something clears it.
    pub until: Option<Timestamp>,
    pub scope: HoldScope,
}

impl Hold {
    fn active(&self, now: Timestamp) -> bool {
        self.until.is_none_or(|until| now < until)
    }
}

/// The state of a link, for display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    NoToken,
    Ready,
    Rejected,
    RateLimited { until: Option<Timestamp> },
}

/// One integration's token and rate-limit hold. Reads no clock; callers pass the time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub token: TokenFact,
    pub hold: Option<Hold>,
}

impl Link {
    /// Precedence: no token, rejected, rate limited, ready.
    pub fn state(&self) -> LinkState {
        match (self.token, self.hold) {
            (TokenFact::Absent, _) => LinkState::NoToken,
            (TokenFact::Rejected, _) => LinkState::Rejected,
            (TokenFact::Present, Some(hold)) => LinkState::RateLimited { until: hold.until },
            (TokenFact::Present, None) => LinkState::Ready,
        }
    }

    /// Whether a read may go out at `now`. Never looks at `Absent`: with no token the read
    /// proceeds (and fails there) as it always has.
    pub fn allows(&self, now: Timestamp, automatic: bool) -> bool {
        if self.token == TokenFact::Rejected {
            return false;
        }
        match self.hold {
            Some(hold) if hold.active(now) => !(automatic || hold.scope == HoldScope::All),
            _ => true,
        }
    }

    /// The token was removed: clears `Rejected`, keeps the hold.
    pub fn clear_token(&mut self) {
        self.token = TokenFact::Absent;
    }

    /// A token was accepted: clears the rejection and the hold.
    pub fn accept_token(&mut self) {
        self.token = TokenFact::Present;
        self.hold = None;
    }

    /// The service refused the token.
    pub fn reject_token(&mut self) {
        self.token = TokenFact::Rejected;
    }

    /// Starts a hold, replacing any earlier one.
    pub fn hold(&mut self, until: Option<Timestamp>, scope: HoldScope) {
        self.hold = Some(Hold { until, scope });
    }

    pub fn release_hold(&mut self) {
        self.hold = None;
    }
}
