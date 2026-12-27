use fuser::SessionACL;

#[derive(Clone, Copy)]
pub enum Access {
    Owner,
    OwnerAndRoot,
}

impl Access {
    pub(crate) fn who(self) -> SessionACL {
        match self {
            Self::Owner => SessionACL::Owner,
            Self::OwnerAndRoot => SessionACL::RootAndOwner,
        }
    }

    pub(crate) fn permissions(self) -> u16 {
        match self {
            Self::Owner => 0o444,
            Self::OwnerAndRoot => 0o400,
        }
    }
}
