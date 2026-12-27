use fuser::SessionACL;

#[derive(Clone, Copy)]
pub enum Access {
    Owner,
}

impl Access {
    pub(crate) fn who(self) -> SessionACL {
        match self {
            Self::Owner => SessionACL::Owner,
        }
    }

    pub(crate) fn permissions(self) -> u16 {
        match self {
            Self::Owner => 0o444,
        }
    }
}
